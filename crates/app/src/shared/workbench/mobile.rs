//! Mobile (narrow viewport) chrome for [`Workbench`]:
//!
//! - Single 44px/52px top header bar with 44x44px touch buttons (22px icons):
//!   left drawer toggle, contextual title (suppressed when Markdown inline title
//!   is visible), editing/reading toggle, document menu, and right drawer toggle.
//! - Full-height slide-over left and right overlay drawers (`min(86vw, 380px)`,
//!   full width at `<= 360px`) covering the full viewport over a dimmed scrim,
//!   with live drag-tracking horizontal swipe open/close, top headers, bottom
//!   full-width 52px view-switcher bars, and touch-sized rows.
//! - 54px floating pill bottom navigation bar (`rounded(27px)`) when the
//!   software keyboard is closed, with 48x48px touch targets (24px icons):
//!   Back, Forward, Quick Switcher, New Tab, Tab count (`[N]`), and Ribbon (`≡`).
//! - Full-screen 2-column card grid Tab Switcher with live horizontal
//!   swipe-to-close cards and 56px bottom bar (`+`, `N tabs ▾`, `Done`).
//! - Slide-up Ribbon action bottom sheet (`≡`) with live drag-down dismiss and
//!   48px touch rows.
//! - 52px mobile keyboard formatting toolbar with a scrollable raised pill of
//!   44x44px buttons (22px icons) and a pinned keyboard-hide button.

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Redo, Undo};
use gpui_kit::component::menu::PopupMenuItem;
use gpui_kit::component::{Disableable as _, Icon, IconName, Selectable as _, h_flex, v_flex};

use super::*;
use crate::shared::commands::Command;
use crate::shared::layout::{Mode, Tab};
use crate::shared::shell::{
    LeftView, MobileSheet, MobileSheetSwipe, MobileSwipe, MobileTabSwipe, SwipeAxis,
};
use crate::shared::text_input::TextInput;

/// Screen-edge margin (CSS px) excluded from horizontal drawer swipe detection
/// so system edge-back gestures remain unobstructed.
const SWIPE_EDGE: f32 = 24.;

/// Drag travel (CSS px) required before locking a swipe gesture to horizontal
/// or vertical so normal scrolling never jitters drawers.
const SWIPE_AXIS_LOCK: f32 = 10.;

/// Minimum horizontal travel (CSS px) required to commit a drawer open/close.
const SWIPE_THRESHOLD: f32 = 60.;

/// Vertical region from the top of the content stage (CSS px) where a downward
/// swipe triggers the mobile Quick Action (Command Palette).
const PULL_DOWN_ZONE: f32 = 180.;

/// Minimum downward travel (CSS px) to display the pull-down indicator.
const PULL_DOWN_SHOW: f32 = 20.;

/// Downward travel (CSS px) that arms and triggers the pull-down Quick Action.
const PULL_DOWN_THRESHOLD: f32 = 72.;

/// Downward drag distance (CSS px) to dismiss the slide-up Ribbon bottom sheet.
const SHEET_DISMISS_THRESHOLD: f32 = 52.;

/// Horizontal drag distance (CSS px) to swipe-close a Tab Switcher card.
const TAB_SWIPE_CLOSE_THRESHOLD: f32 = 72.;

/// Builds a touch-sized circular ghost icon button with an explicit icon size.
fn mobile_icon_button(
    id: impl Into<ElementId>,
    icon: Icon,
    icon_size: Pixels,
    box_size: Pixels,
) -> Button {
    Button::new(id)
        .ghost()
        .rounded_full()
        .w(box_size)
        .h(box_size)
        .p_0()
        .child(icon.with_size(icon_size))
}

/// Markdown formatting operations offered in the mobile keyboard toolbar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MarkdownFormat {
    Undo,
    Redo,
    Bold,
    Italic,
    Strikethrough,
    InlineCode,
    Heading,
    WikiLink,
    Checklist,
    BulletList,
    NumberedList,
    Quote,
    Indent,
    Outdent,
    CommandPalette,
    HideKeyboard,
}

impl<B: Hooks> Workbench<B> {
    /// Compact status strip shown beneath the mobile top bar whenever the
    /// client is not online (connecting / offline / signed out / revoked) or
    /// actively uploading encrypted attachments.
    fn render_mobile_status_strip(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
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
        let status_info: Option<(SharedString, Hsla, Hsla)> = match &self.status {
            Status::Online => None,
            Status::Connecting => {
                Some((tr("status.connecting"), theme.muted, theme.muted_foreground))
            }
            Status::Offline(_) => Some((
                tr("status.offline"),
                theme.warning.opacity(0.16),
                theme.warning_foreground,
            )),
            Status::SignedOut | Status::Revoked => Some((
                tr("status.signed_out"),
                theme.danger.opacity(0.14),
                theme.danger,
            )),
        };
        if uploading.is_none() && status_info.is_none() {
            return None;
        }
        let mut strip = v_flex().w_full().flex_none();
        if let Some((label, bg, fg)) = status_info {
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
                            .child(
                                Icon::new(if matches!(self.status, Status::Offline(_)) {
                                    IconName::TriangleAlert
                                } else {
                                    IconName::CircleAlert
                                })
                                .size(px(13.)),
                            )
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

    /// Renders the complete narrow (mobile) workbench layout.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_mobile_shell(
        &self,
        main: AnyElement,
        viewport_width: Pixels,
        inset_top: Pixels,
        inset_bottom: Pixels,
        keyboard_open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.shell.mobile_sheet == MobileSheet::Tabs {
            return self.render_mobile_tab_switcher_overlay(
                viewport_width,
                inset_top,
                inset_bottom,
                cx,
            );
        }

        let left_open = self.sidebar_open;
        let right_open = !left_open && self.shell.right_open;
        let ribbon_open = self.shell.mobile_sheet == MobileSheet::Ribbon;
        let replace_main =
            right_open && self.shell.right == crate::shared::shell::RightView::Comments;
        let pointer_surface = self.active_tab().is_some_and(|open| {
            !open.as_text
                && open
                    .view
                    .as_ref()
                    .is_some_and(|view| view.read(cx).has_pointer_surface())
        });
        let top_bar_height = if viewport_width < px(600.) {
            px(44.)
        } else {
            px(52.)
        };
        let top_bar_bottom = inset_top + top_bar_height;

        // On ultra-narrow viewports (<= 360px, e.g. 320px WCAG reflow), let the
        // drawer fill the width so every sidebar control fits without clipping;
        // on wider phones/tablets, match `min(86vw, 380px)` with a tappable scrim.
        let full_drawer = viewport_width <= px(360.) || replace_main;
        let drawer_width = if full_drawer {
            viewport_width
        } else {
            (viewport_width * 0.86).min(px(380.))
        };
        let drawer_w_f32 = f32::from(drawer_width).max(1.);

        // Determine live horizontal drag offset and whether a drawer is actively
        // peeking in from closed or sliding out from open.
        let horiz_dx = self
            .shell
            .mobile_swipe
            .filter(|swipe| swipe.horizontal_eligible && swipe.axis == Some(SwipeAxis::Horizontal))
            .map(|swipe| f32::from(swipe.current.x - swipe.start.x))
            .unwrap_or(0.);

        let show_left_drawer = left_open || (!right_open && horiz_dx > 0.);
        let show_right_drawer = !show_left_drawer && (right_open || (!left_open && horiz_dx < 0.));

        let drawer_overlay: Option<AnyElement> = if show_left_drawer {
            let offset_x = if left_open {
                horiz_dx.clamp(-drawer_w_f32, 0.)
            } else {
                (horiz_dx - drawer_w_f32).clamp(-drawer_w_f32, 0.)
            };
            let progress = ((drawer_w_f32 + offset_x) / drawer_w_f32).clamp(0., 1.);
            let scrim_color = cx.theme().foreground.opacity(0.32 * progress);
            Some(
                div()
                    .id("mobile-left-drawer-host")
                    .absolute()
                    .inset_0()
                    .overflow_hidden()
                    .child(
                        div()
                            .id("mobile-left-scrim")
                            .absolute()
                            .inset_0()
                            .bg(scrim_color)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.sidebar_open = false;
                                    this.shell.mobile_swipe = None;
                                    cx.notify();
                                }),
                            ),
                    )
                    .child(
                        div()
                            .id("mobile-left-drawer")
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left(px(offset_x))
                            .w(drawer_width)
                            .shadow_lg()
                            .child(self.render_narrow_sidebar(inset_top, inset_bottom, window, cx)),
                    )
                    .into_any_element(),
            )
        } else if show_right_drawer {
            let offset_right = if right_open {
                (-horiz_dx).clamp(-drawer_w_f32, 0.)
            } else {
                ((-horiz_dx) - drawer_w_f32).clamp(-drawer_w_f32, 0.)
            };
            let progress = ((drawer_w_f32 + offset_right) / drawer_w_f32).clamp(0., 1.);
            let scrim_color = cx.theme().foreground.opacity(0.32 * progress);
            Some(
                div()
                    .id("mobile-right-drawer-host")
                    .absolute()
                    .inset_0()
                    .overflow_hidden()
                    .child(
                        div()
                            .id("mobile-right-scrim")
                            .absolute()
                            .inset_0()
                            .bg(scrim_color)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.shell.right_open = false;
                                    this.shell.mobile_swipe = None;
                                    cx.notify();
                                }),
                            ),
                    )
                    .child(
                        div()
                            .id("mobile-right-drawer")
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .right(px(offset_right))
                            .w(drawer_width)
                            .shadow_lg()
                            .child(self.render_narrow_right_sidebar(
                                inset_top,
                                inset_bottom,
                                window,
                                cx,
                            )),
                    )
                    .into_any_element(),
            )
        } else {
            None
        };

        let pull_indicator = self.shell.mobile_swipe.and_then(|swipe| {
            if !swipe.pull_eligible
                || left_open
                || right_open
                || ribbon_open
                || swipe.axis == Some(SwipeAxis::Horizontal)
            {
                return None;
            }
            let dy = swipe.current.y - swipe.start.y;
            let dx = (swipe.current.x - swipe.start.x).abs();
            if dy < px(PULL_DOWN_SHOW) || dy <= dx * 1.3 {
                return None;
            }
            let activated = dy >= px(PULL_DOWN_THRESHOLD);
            let theme = cx.theme();
            let fg = if activated {
                theme.primary
            } else {
                theme.muted_foreground
            };
            let label = if activated {
                tr("mobile.pull_down_release")
            } else {
                tr("mobile.pull_down_hint")
            };
            Some(
                h_flex()
                    .id("mobile-pull-down-action")
                    .test_support()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .py_3()
                    .px_6()
                    .gap_2()
                    .items_center()
                    .justify_center()
                    .bg(theme.background.opacity(0.94))
                    .border_b_1()
                    .border_color(if activated {
                        theme.primary.opacity(0.4)
                    } else {
                        theme.border
                    })
                    .text_sm()
                    .font_weight(if activated {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(fg)
                    .child(
                        Icon::new(Lucide::SquareTerminal)
                            .with_size(px(18.))
                            .text_color(fg),
                    )
                    .child(label)
                    .into_any_element(),
            )
        });

        let show_editor_toolbar =
            keyboard_open && !left_open && !right_open && self.can_format_active(cx);

        let shell = v_flex()
            .id("mobile-shell")
            .relative()
            .w_full()
            .flex_1()
            .min_h_0()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, _| {
                    if this.shell.mobile_sheet == MobileSheet::None {
                        let pull_zone = if pointer_surface {
                            px(48.)
                        } else {
                            px(PULL_DOWN_ZONE)
                        };
                        let pull_eligible = !this.sidebar_open
                            && !this.shell.right_open
                            && event.position.y >= top_bar_bottom
                            && event.position.y <= top_bar_bottom + pull_zone;
                        let drawer_open = this.sidebar_open || this.shell.right_open;
                        let horizontal_eligible = (drawer_open || !pointer_surface)
                            && event.position.x > px(SWIPE_EDGE)
                            && event.position.x < viewport_width - px(SWIPE_EDGE);
                        this.shell.mobile_swipe = Some(MobileSwipe {
                            start: event.position,
                            current: event.position,
                            pull_eligible,
                            horizontal_eligible,
                            axis: None,
                        });
                    } else {
                        this.shell.mobile_swipe = None;
                    }
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                let Some(mut swipe) = this.shell.mobile_swipe else {
                    return;
                };
                if event.pressed_button != Some(MouseButton::Left) {
                    this.shell.mobile_swipe = None;
                    cx.notify();
                    return;
                }
                let prev_dy = swipe.current.y - swipe.start.y;
                let dx = event.position.x - swipe.start.x;
                let dy = event.position.y - swipe.start.y;
                if swipe.axis.is_none()
                    && (dx.abs() >= px(SWIPE_AXIS_LOCK) || dy.abs() >= px(SWIPE_AXIS_LOCK))
                {
                    if dx.abs() > dy.abs() * 1.25 && swipe.horizontal_eligible {
                        swipe.axis = Some(SwipeAxis::Horizontal);
                    } else {
                        swipe.axis = Some(SwipeAxis::Vertical);
                    }
                }
                swipe.current = event.position;
                this.shell.mobile_swipe = Some(swipe);
                if swipe.axis == Some(SwipeAxis::Horizontal)
                    || (swipe.pull_eligible
                        && (dy >= px(PULL_DOWN_SHOW) || prev_dy >= px(PULL_DOWN_SHOW)))
                {
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseUpEvent, window, cx| {
                    let Some(swipe) = this.shell.mobile_swipe.take() else {
                        return;
                    };
                    if this.shell.mobile_sheet != MobileSheet::None {
                        cx.notify();
                        return;
                    }
                    let dx = event.position.x - swipe.start.x;
                    let dy = event.position.y - swipe.start.y;
                    // Vertical pull-down from the upper stage opens the Command Palette.
                    if swipe.pull_eligible
                        && swipe.axis != Some(SwipeAxis::Horizontal)
                        && dy >= px(PULL_DOWN_THRESHOLD)
                        && dy > dx.abs() * 1.3
                    {
                        this.run_command(Command::ShowCommands, window, cx);
                        cx.notify();
                        return;
                    }
                    // Horizontal drag commits drawer open/close when travel exceeds threshold.
                    let commit_threshold = px(SWIPE_THRESHOLD.min(drawer_w_f32 * 0.28));
                    if !swipe.horizontal_eligible
                        || swipe.axis == Some(SwipeAxis::Vertical)
                        || dx.abs() < commit_threshold
                        || dy.abs() > dx.abs() * 0.75
                    {
                        cx.notify();
                        return;
                    }
                    if dx > px(0.) {
                        if this.shell.right_open {
                            this.shell.right_open = false;
                        } else if !this.sidebar_open {
                            this.sidebar_open = true;
                        }
                    } else if this.sidebar_open {
                        this.sidebar_open = false;
                    } else if !this.shell.right_open {
                        this.shell.right_open = true;
                    }
                    cx.notify();
                }),
            )
            .child(self.render_mobile_top_bar(
                left_open,
                right_open,
                top_bar_height,
                inset_top,
                window,
                cx,
            ))
            .children(self.render_mobile_status_strip(cx))
            .child(
                div()
                    .id("mobile-content-stage")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .when(!replace_main, |this| {
                        this.child(
                            div()
                                .relative()
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .flex()
                                .child(main),
                        )
                    })
                    .children(pull_indicator),
            )
            .when(show_editor_toolbar, |this| {
                this.child(self.render_mobile_editor_toolbar(cx))
            })
            .when(!keyboard_open, |this| {
                this.child(self.render_mobile_nav_bar(inset_bottom, cx))
            })
            .children(drawer_overlay)
            .when(ribbon_open, |this| {
                this.child(self.render_mobile_ribbon_sheet(inset_bottom, cx))
            });

        shell.into_any_element()
    }

    /// Single mobile header bar (44px on phones, 52px on compact tablets):
    /// `[Left Drawer]   Title   [Edit/Read] [More …] [Right Drawer]`
    fn render_mobile_top_bar(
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
        let scratch_ttl = scratch_id.and_then(|id| self.scratch_note(id).map(|note| note.ttl));
        let can_save_scratch = self.workspace.is_some_and(|ws| self.can_edit_in(ws));
        let mode = tab.as_ref().map(|tab| tab.mode);
        let open_doc = tab
            .as_ref()
            .and_then(Tab::document)
            .and_then(|(ws, res)| self.editing.open.get(&(pane_id, ws, res)));
        let typed = open_doc.is_some_and(|open| open.kind.is_some() && !open.as_text);
        let text_toggle =
            open_doc.and_then(|open| Some((open.as_text, self.type_name(open.kind.as_deref()?))));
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

        let more = (!left_open && !right_open && tab.is_some()).then(|| {
            let this = cx.entity().downgrade();
            let plugin_actions = self.plugin_document_actions(cx);
            let doc_id = tab.as_ref().and_then(Tab::document);
            let can_share = !self.is_guest() && doc_id.is_some();
            mobile_icon_button(
                "document-menu",
                Icon::new(IconName::EllipsisVertical),
                px(22.),
                px(44.),
            )
            .tooltip(tr("tabs.document_menu"))
            .accessibility_label(tr("tabs.document_menu"))
            .dropdown_menu_with_anchor(
                Anchor::TopRight,
                move |mut menu, window, cx| {
                    if can_close_tab {
                        let wb = this.clone();
                        menu = menu
                            .item(PopupMenuItem::new(tr("common.close")).on_click(
                                move |_, window, cx| {
                                    wb.update(cx, |this, cx| {
                                        this.editing.layout.focus(pane_id);
                                        this.run_command(Command::CloseTab, window, cx);
                                    })
                                    .ok();
                                },
                            ))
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
                                    if let Some(view) = B::sharing_view(this, document, cx) {
                                        crate::shared::theme_parts::open_panel_dialog(
                                            tr("sharing.page"),
                                            view,
                                            window,
                                            cx,
                                        );
                                    }
                                })
                                .ok();
                            },
                        ));
                    }
                    let menu = B::document_menu(&this, menu, window, cx);
                    Workbench::<B>::with_plugin_actions(&this, menu, &plugin_actions)
                },
            )
        });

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

    /// 54px floating pill bottom navigation bar with 48x48px touch targets (24px icons):
    /// `‹` (Back) · `›` (Forward) · `Search` (Quick Switcher) · `+` (New tab) · `[N]` (Tabs) · `≡` (Menu)
    fn render_mobile_nav_bar(&self, inset_bottom: Pixels, cx: &mut Context<Self>) -> AnyElement {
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

    /// Full-screen Tab Switcher: 2-column card grid + bottom bar
    /// (`+`, `N tabs ▾`, `Done`).
    fn render_mobile_tab_switcher_overlay(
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
        let tabs: Vec<(usize, String, String, String)> = if pane.tabs.is_empty() {
            vec![(
                0,
                tr("tabs.new_tab").to_string(),
                "/".to_owned(),
                String::new(),
            )]
        } else {
            pane.tabs
                .iter()
                .enumerate()
                .map(|(idx, tab)| {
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
                    (idx, title, folder, snippet)
                })
                .collect()
        };
        let tab_count = tabs.len();
        let two_cols = viewport_width >= px(340.);

        let active_tab_swipe = self.shell.mobile_tab_swipe;
        let make_card = |(index, title, folder, snippet): (usize, String, String, String)| {
            let selected = index == active;
            let border_color = if selected {
                theme.primary
            } else {
                theme.border
            };
            let title_label: SharedString = title.into();
            let swipe_dx = active_tab_swipe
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
                            && (event.position.x - swipe.start_x).abs()
                                >= px(TAB_SWIPE_CLOSE_THRESHOLD)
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
                                    ElementId::NamedInteger(
                                        "mobile-tab-close".into(),
                                        index as u64,
                                    ),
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
        };

        let mut rows: Vec<AnyElement> = Vec::new();
        if two_cols {
            let mut iter = tabs.into_iter();
            while let Some(first) = iter.next() {
                let mut row = h_flex().w_full().gap(px(12.)).child(make_card(first));
                if let Some(second) = iter.next() {
                    row = row.child(make_card(second));
                } else {
                    row = row.child(div().flex_1().min_w_0());
                }
                rows.push(row.into_any_element());
            }
        } else {
            for item in tabs {
                rows.push(make_card(item));
            }
        }

        let this = cx.entity().downgrade();
        let tabs_label = crate::i18n::count("count.tabs", tab_count);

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
            .child(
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
                        mobile_icon_button(
                            "mobile-tabs-new",
                            Icon::new(Lucide::Plus),
                            px(24.),
                            px(44.),
                        )
                        .tooltip(tr("tabs.new_tab"))
                        .accessibility_label(tr("tabs.new_tab"))
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.shell.mobile_tab_swipe = None;
                                this.shell.mobile_sheet = MobileSheet::None;
                                this.editing.layout.focus(pane_id);
                                this.new_tab(window, cx);
                                cx.notify();
                            },
                        )),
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
                            .dropdown_menu_with_anchor(
                                Anchor::BottomLeft,
                                move |mut menu, _, cx| {
                                    let show_temporary = this.upgrade().is_some_and(|wb| {
                                        let wb = wb.read(cx);
                                        wb.features.temporary_notes && !wb.is_guest()
                                    });
                                    let wb = this.clone();
                                    menu =
                                        menu.item(PopupMenuItem::new(tr("tabs.new_tab")).on_click(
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
                                            PopupMenuItem::new(tr("command.new_temporary_note"))
                                                .on_click(move |_, window, cx| {
                                                    wb.update(cx, |this, cx| {
                                                        this.shell.mobile_sheet = MobileSheet::None;
                                                        this.editing.layout.focus(pane_id);
                                                        this.open_temporary_note(window, cx);
                                                    })
                                                    .ok();
                                                }),
                                        );
                                    }
                                    if tab_count > 1 {
                                        let wb = this.clone();
                                        menu = menu.separator().item(
                                            PopupMenuItem::new(tr("tabs.close_others")).on_click(
                                                move |_, window, cx| {
                                                    wb.update(cx, |this, cx| {
                                                        this.close_other_tabs(
                                                            pane_id, active, window, cx,
                                                        );
                                                        this.shell.mobile_sheet = MobileSheet::None;
                                                        cx.notify();
                                                    })
                                                    .ok();
                                                },
                                            ),
                                        );
                                    }
                                    menu
                                },
                            ),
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
                    ),
            )
            .into_any_element()
    }

    /// Slide-up Ribbon action bottom sheet.
    fn render_mobile_ribbon_sheet(
        &self,
        inset_bottom: Pixels,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();

        type ClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;
        let row = |id: SharedString, icon: Icon, label: SharedString, on_click: ClickHandler| {
            Button::new(id)
                .ghost()
                .w_full()
                .h(px(48.))
                .px_4()
                .rounded(px(12.))
                .justify_start()
                .child(
                    h_flex()
                        .w_full()
                        .gap_3()
                        .items_center()
                        .child(icon.with_size(px(20.)).text_color(theme.muted_foreground))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(15.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.foreground)
                                .truncate()
                                .child(label),
                        ),
                )
                .on_click(move |ev, window, cx| on_click(ev, window, cx))
                .into_any_element()
        };

        let mut items: Vec<AnyElement> = vec![
            row(
                "mobile-ribbon-go-to".into(),
                Icon::new(Lucide::FileSearch),
                Command::GoToDocument.title().into(),
                Box::new(cx.listener(|this, _, window, cx| {
                    this.shell.mobile_sheet = MobileSheet::None;
                    this.run_command(Command::GoToDocument, window, cx);
                })),
            ),
            row(
                "mobile-ribbon-search".into(),
                Icon::new(Lucide::Search),
                tr("shell.search"),
                Box::new(cx.listener(|this, _, window, cx| {
                    this.shell.mobile_sheet = MobileSheet::None;
                    this.shell.right_open = false;
                    this.shell.left = LeftView::Search;
                    this.sidebar_open = true;
                    this.search
                        .update(cx, |search, cx| search.focus(window, cx));
                    cx.notify();
                })),
            ),
            row(
                "mobile-ribbon-commands".into(),
                Icon::new(Lucide::SquareTerminal),
                Command::ShowCommands.title().into(),
                Box::new(cx.listener(|this, _, window, cx| {
                    this.shell.mobile_sheet = MobileSheet::None;
                    this.run_command(Command::ShowCommands, window, cx);
                })),
            ),
        ];

        if self.features.daily_notes {
            items.push(row(
                "mobile-ribbon-daily-note".into(),
                Icon::new(Lucide::Calendar),
                Command::OpenDailyNote.title().into(),
                Box::new(cx.listener(|this, _, window, cx| {
                    this.shell.mobile_sheet = MobileSheet::None;
                    this.run_command(Command::OpenDailyNote, window, cx);
                })),
            ));
        }
        if self.features.temporary_notes && !self.is_guest() {
            items.push(row(
                "mobile-ribbon-temporary-note".into(),
                Icon::new(Lucide::StickyNote),
                Command::NewTemporaryNote.title().into(),
                Box::new(cx.listener(|this, _, window, cx| {
                    this.shell.mobile_sheet = MobileSheet::None;
                    this.run_command(Command::NewTemporaryNote, window, cx);
                })),
            ));
        }
        if self.features.templates {
            items.push(row(
                "mobile-ribbon-insert-template".into(),
                Icon::new(Lucide::FileCode),
                Command::InsertTemplate.title().into(),
                Box::new(cx.listener(|this, _, window, cx| {
                    this.shell.mobile_sheet = MobileSheet::None;
                    this.run_command(Command::InsertTemplate, window, cx);
                })),
            ));
        }
        if self.features.bookmarks {
            items.push(row(
                "mobile-ribbon-bookmarks".into(),
                Icon::new(Lucide::Bookmark),
                tr("features.bookmarks"),
                Box::new(cx.listener(|this, _, _, cx| {
                    this.shell.mobile_sheet = MobileSheet::None;
                    this.shell.right_open = false;
                    this.shell.left = LeftView::Bookmarks;
                    this.sidebar_open = true;
                    cx.notify();
                })),
            ));
        }

        for command in self
            .plugin_commands()
            .into_iter()
            .filter(|command| command.ribbon)
        {
            let id: SharedString =
                format!("mobile-ribbon-plugin-{}-{}", command.plugin, command.id).into();
            let plugin = command.plugin.clone();
            let cmd_id = command.id.clone();
            let label: SharedString = command.title.clone().into();
            items.push(row(
                id,
                command.icon.icon(),
                label,
                Box::new(cx.listener(move |this, _, window, cx| {
                    this.shell.mobile_sheet = MobileSheet::None;
                    this.run_plugin_command(&plugin, &cmd_id, window, cx);
                })),
            ));
        }

        items.push(
            div()
                .w_full()
                .h(px(1.))
                .my_1()
                .bg(theme.border)
                .into_any_element(),
        );
        items.push(row(
            "mobile-ribbon-settings".into(),
            Icon::new(Lucide::Settings),
            tr("shell.settings"),
            Box::new(cx.listener(|this, _, window, cx| {
                this.shell.mobile_sheet = MobileSheet::None;
                this.open_settings(None, window, cx);
            })),
        ));
        items.push(row(
            "mobile-ribbon-shortcuts".into(),
            Icon::new(Lucide::Keyboard),
            Command::KeyboardShortcuts.title().into(),
            Box::new(cx.listener(|this, _, window, cx| {
                this.shell.mobile_sheet = MobileSheet::None;
                this.run_command(Command::KeyboardShortcuts, window, cx);
            })),
        ));

        let sheet_dy = self
            .shell
            .mobile_sheet_swipe
            .map(|s| f32::from(s.current_y - s.start_y).max(0.))
            .unwrap_or(0.);
        let scrim_opacity = 0.32 * (1. - (sheet_dy / 260.).clamp(0., 1.));

        v_flex()
            .id("mobile-ribbon-overlay")
            .test_support()
            .absolute()
            .inset_0()
            .overflow_hidden()
            .justify_end()
            .bg(theme.foreground.opacity(scrim_opacity))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.shell.mobile_sheet_swipe = None;
                    this.shell.mobile_sheet = MobileSheet::None;
                    cx.notify();
                }),
            )
            .child(
                v_flex()
                    .id("mobile-ribbon-sheet")
                    .w_full()
                    .max_h(px(500.))
                    .when(sheet_dy > 0., |this| this.mb(px(-sheet_dy)))
                    .bg(theme.background)
                    .text_color(theme.foreground)
                    .border_t_1()
                    .border_color(theme.border)
                    .rounded_t(px(20.))
                    .shadow_lg()
                    .pt(px(8.))
                    .pb(inset_bottom + px(12.))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.shell.mobile_sheet_swipe = Some(MobileSheetSwipe {
                                start_y: event.position.y,
                                current_y: event.position.y,
                            });
                        }),
                    )
                    .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                        let Some(mut swipe) = this.shell.mobile_sheet_swipe else {
                            return;
                        };
                        if event.pressed_button != Some(MouseButton::Left) {
                            this.shell.mobile_sheet_swipe = None;
                            cx.notify();
                            return;
                        }
                        swipe.current_y = event.position.y;
                        this.shell.mobile_sheet_swipe = Some(swipe);
                        cx.notify();
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseUpEvent, _, cx| {
                            let Some(swipe) = this.shell.mobile_sheet_swipe.take() else {
                                return;
                            };
                            if event.position.y - swipe.start_y >= px(SHEET_DISMISS_THRESHOLD) {
                                this.shell.mobile_sheet = MobileSheet::None;
                            }
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .id("mobile-ribbon-handle")
                            .test_support()
                            .w_full()
                            .py_2()
                            .flex()
                            .justify_center()
                            .child(div().w(px(40.)).h(px(4.)).rounded_full().bg(theme.border)),
                    )
                    .child(
                        v_flex()
                            .id("mobile-ribbon-items")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .px_2()
                            .gap(px(2.))
                            .children(items),
                    ),
            )
            .into_any_element()
    }

    /// Whether the active tab is an editable Markdown document in an editing
    /// mode (Source or Rendered), so the mobile keyboard toolbar applies.
    fn can_format_active(&self, cx: &App) -> bool {
        let Some(open) = self.active_tab() else {
            return false;
        };
        if open.kind.is_some() && !open.as_text {
            return false;
        }
        matches!(self.mode(), Some(Mode::Source | Mode::Rendered))
            && open.editor.read(cx).editable()
    }

    /// 52px mobile keyboard formatting toolbar with a scrollable raised pill of
    /// 44x44px touch buttons (22px icons) and a pinned keyboard-dismiss button.
    fn render_mobile_editor_toolbar(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let tool = |id: &'static str, icon: Lucide, label: SharedString, fmt: MarkdownFormat| {
            mobile_icon_button(id, Icon::new(icon), px(22.), px(44.))
                .flex_none()
                .tooltip(label.clone())
                .accessibility_label(label)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.apply_mobile_format(fmt, window, cx);
                }))
        };

        h_flex()
            .id("mobile-editor-toolbar")
            .role(Role::Toolbar)
            .aria_label(tr("mobile.editor_toolbar"))
            .test_support()
            .w_full()
            .h(px(52.))
            .px_2()
            .gap_2()
            .flex_none()
            .items_center()
            .bg(theme.background)
            .child(
                h_flex()
                    .id("mobile-editor-toolbar-list")
                    .flex_1()
                    .min_w_0()
                    .h(px(44.))
                    .px_1()
                    .rounded(px(22.))
                    .bg(theme.sidebar)
                    .border_1()
                    .border_color(theme.border)
                    .shadow_sm()
                    .overflow_x_scroll()
                    .items_center()
                    .child(tool(
                        "mobile-fmt-undo",
                        Lucide::Undo2,
                        tr("mobile.fmt_undo"),
                        MarkdownFormat::Undo,
                    ))
                    .child(tool(
                        "mobile-fmt-redo",
                        Lucide::Redo2,
                        tr("mobile.fmt_redo"),
                        MarkdownFormat::Redo,
                    ))
                    .child(tool(
                        "mobile-fmt-bold",
                        Lucide::Bold,
                        tr("mobile.fmt_bold"),
                        MarkdownFormat::Bold,
                    ))
                    .child(tool(
                        "mobile-fmt-italic",
                        Lucide::Italic,
                        tr("mobile.fmt_italic"),
                        MarkdownFormat::Italic,
                    ))
                    .child(tool(
                        "mobile-fmt-strike",
                        Lucide::Strikethrough,
                        tr("mobile.fmt_strike"),
                        MarkdownFormat::Strikethrough,
                    ))
                    .child(tool(
                        "mobile-fmt-code",
                        Lucide::Code,
                        tr("mobile.fmt_code"),
                        MarkdownFormat::InlineCode,
                    ))
                    .child(tool(
                        "mobile-fmt-heading",
                        Lucide::Heading,
                        tr("mobile.fmt_heading"),
                        MarkdownFormat::Heading,
                    ))
                    .child(tool(
                        "mobile-fmt-link",
                        Lucide::Link,
                        tr("mobile.fmt_link"),
                        MarkdownFormat::WikiLink,
                    ))
                    .child(tool(
                        "mobile-fmt-checklist",
                        Lucide::ListTodo,
                        tr("mobile.fmt_checklist"),
                        MarkdownFormat::Checklist,
                    ))
                    .child(tool(
                        "mobile-fmt-list",
                        Lucide::List,
                        tr("mobile.fmt_list"),
                        MarkdownFormat::BulletList,
                    ))
                    .child(tool(
                        "mobile-fmt-numbered",
                        Lucide::ListOrdered,
                        tr("mobile.fmt_numbered_list"),
                        MarkdownFormat::NumberedList,
                    ))
                    .child(tool(
                        "mobile-fmt-quote",
                        Lucide::Quote,
                        tr("mobile.fmt_quote"),
                        MarkdownFormat::Quote,
                    ))
                    .child(tool(
                        "mobile-fmt-indent",
                        Lucide::ListIndentIncrease,
                        tr("mobile.fmt_indent"),
                        MarkdownFormat::Indent,
                    ))
                    .child(tool(
                        "mobile-fmt-outdent",
                        Lucide::ListIndentDecrease,
                        tr("mobile.fmt_outdent"),
                        MarkdownFormat::Outdent,
                    ))
                    .child(tool(
                        "mobile-fmt-commands",
                        Lucide::SquareTerminal,
                        tr("mobile.fmt_commands"),
                        MarkdownFormat::CommandPalette,
                    )),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(44.))
                    .h(px(44.))
                    .rounded_full()
                    .bg(theme.sidebar)
                    .border_1()
                    .border_color(theme.border)
                    .shadow_sm()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(tool(
                        "mobile-fmt-hide-kb",
                        Lucide::KeyboardOff,
                        tr("mobile.fmt_hide_keyboard"),
                        MarkdownFormat::HideKeyboard,
                    )),
            )
            .into_any_element()
    }

    /// Applies a mobile formatting toolbar action to the active Source or
    /// Rendered Markdown editor as a single undoable edit.
    pub(super) fn apply_mobile_format(
        &mut self,
        format: MarkdownFormat,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match format {
            MarkdownFormat::CommandPalette => {
                self.run_command(Command::ShowCommands, window, cx);
                return;
            }
            MarkdownFormat::HideKeyboard => {
                window.focus(&self.focus, cx);
                return;
            }
            _ => {}
        }
        let Some((editor, rendered)) = self
            .active_tab()
            .map(|open| (open.editor.clone(), open.rendered.clone()))
        else {
            return;
        };
        if !editor.read(cx).editable() {
            return;
        }
        let target_input = if matches!(self.mode(), Some(Mode::Rendered | Mode::Source)) {
            rendered.and_then(|rendered| rendered.read(cx).active_input())
        } else {
            None
        };

        if let Some(input) = target_input {
            apply_format_to_input(&input, format, window, cx);
        } else {
            let body = editor.read(cx).body().clone();
            apply_format_to_input(&body, format, window, cx);
        }
    }
}

fn apply_format_to_input<T: TextInput + Focusable>(
    input: &Entity<T>,
    format: MarkdownFormat,
    window: &mut Window,
    cx: &mut App,
) {
    match format {
        MarkdownFormat::Undo => {
            input.focus_handle(cx).focus(window, cx);
            window.dispatch_action(Box::new(Undo), cx);
        }
        MarkdownFormat::Redo => {
            input.focus_handle(cx).focus(window, cx);
            window.dispatch_action(Box::new(Redo), cx);
        }
        MarkdownFormat::Indent => {
            if !crate::shared::lists::apply(input, crate::shared::lists::Key::Indent, window, cx) {
                prefix_current_line(input, "  ", window, cx);
            }
        }
        MarkdownFormat::Outdent => {
            if !crate::shared::lists::apply(input, crate::shared::lists::Key::Outdent, window, cx) {
                unprefix_current_line(input, "  ", window, cx);
            }
        }
        MarkdownFormat::Heading => cycle_heading(input, window, cx),
        MarkdownFormat::Bold => toggle_wrap_selection(input, "**", "**", window, cx),
        MarkdownFormat::Italic => toggle_wrap_selection(input, "*", "*", window, cx),
        MarkdownFormat::Strikethrough => toggle_wrap_selection(input, "~~", "~~", window, cx),
        MarkdownFormat::InlineCode => toggle_wrap_selection(input, "`", "`", window, cx),
        MarkdownFormat::WikiLink => toggle_wrap_selection(input, "[[", "]]", window, cx),
        MarkdownFormat::BulletList => toggle_line_prefix(input, "- ", window, cx),
        MarkdownFormat::NumberedList => toggle_line_prefix(input, "1. ", window, cx),
        MarkdownFormat::Checklist => toggle_line_prefix(input, "- [ ] ", window, cx),
        MarkdownFormat::Quote => toggle_line_prefix(input, "> ", window, cx),
        MarkdownFormat::CommandPalette | MarkdownFormat::HideKeyboard => {}
    }
}

/// Wraps the selection (or inserts an empty pair with the caret inside), and
/// unwraps when the selection is already bounded by `prefix` / `suffix` either
/// inside or immediately outside the selection.
fn toggle_wrap_selection<T: TextInput>(
    input: &Entity<T>,
    prefix: &str,
    suffix: &str,
    window: &mut Window,
    cx: &mut App,
) {
    let (text, range) = {
        let state = input.read(cx);
        (state.value().to_string(), state.selected_range())
    };
    let (next, next_sel) =
        crate::shared::rendered_markdown::toggle_inline_wrap(&text, range, prefix, suffix);
    if let Some((start, removed, inserted)) = refmd_model::splice(&text, &next) {
        input.update(cx, |input, cx| {
            input.set_selected_range(start..(start + removed), cx);
            input.replace(inserted.to_owned().into(), window, cx);
            input.set_selected_range(next_sel, cx);
        });
    }
}

/// Cycles the current line's Markdown heading prefix (`# ` → `## ` → … →
/// `###### ` → none).
fn cycle_heading<T: TextInput>(input: &Entity<T>, window: &mut Window, cx: &mut App) {
    let (text, range) = {
        let state = input.read(cx);
        (state.value().to_string(), state.selected_range())
    };
    let pos = range.start.min(text.len());
    if !text.is_char_boundary(pos) {
        return;
    }
    let line_start = text[..pos].rfind('\n').map_or(0, |idx| idx + 1);
    let line = &text[line_start..];
    let hashes = line.bytes().take_while(|&b| b == b'#').count();
    let existing_len = if (1..=6).contains(&hashes) && line.as_bytes().get(hashes) == Some(&b' ') {
        hashes + 1
    } else {
        0
    };
    let next = if existing_len == 0 {
        "# ".to_owned()
    } else if hashes >= 6 {
        String::new()
    } else {
        format!("{} ", "#".repeat(hashes + 1))
    };
    let new_caret = pos
        .saturating_sub(existing_len)
        .saturating_add(next.len())
        .max(line_start);
    input.update(cx, |input, cx| {
        input.set_selected_range(line_start..(line_start + existing_len), cx);
        input.replace(next.into(), window, cx);
        input.set_selected_range(new_caret..new_caret, cx);
    });
}

fn toggle_line_prefix<T: TextInput>(
    input: &Entity<T>,
    prefix: &str,
    window: &mut Window,
    cx: &mut App,
) {
    let (text, range) = {
        let state = input.read(cx);
        (state.value().to_string(), state.selected_range())
    };
    let pos = range.start.min(text.len());
    if !text.is_char_boundary(pos) {
        return;
    }
    let line_start = text[..pos].rfind('\n').map_or(0, |idx| idx + 1);
    if text[line_start..].starts_with(prefix) {
        unprefix_current_line(input, prefix, window, cx);
    } else {
        prefix_current_line(input, prefix, window, cx);
    }
}

fn prefix_current_line<T: TextInput>(
    input: &Entity<T>,
    prefix: &str,
    window: &mut Window,
    cx: &mut App,
) {
    let (text, range) = {
        let state = input.read(cx);
        (state.value().to_string(), state.selected_range())
    };
    let pos = range.start.min(text.len());
    if !text.is_char_boundary(pos) {
        return;
    }
    let line_start = text[..pos].rfind('\n').map_or(0, |idx| idx + 1);
    let new_caret = pos + prefix.len();
    input.update(cx, |input, cx| {
        input.set_selected_range(line_start..line_start, cx);
        input.replace(prefix.to_owned().into(), window, cx);
        input.set_selected_range(new_caret..new_caret, cx);
    });
}

fn unprefix_current_line<T: TextInput>(
    input: &Entity<T>,
    prefix: &str,
    window: &mut Window,
    cx: &mut App,
) {
    let (text, range) = {
        let state = input.read(cx);
        (state.value().to_string(), state.selected_range())
    };
    let pos = range.start.min(text.len());
    if !text.is_char_boundary(pos) {
        return;
    }
    let line_start = text[..pos].rfind('\n').map_or(0, |idx| idx + 1);
    let remove_len = if text[line_start..].starts_with(prefix) {
        prefix.len()
    } else if text[line_start..].starts_with('\t') {
        1
    } else {
        return;
    };
    let new_caret = pos.saturating_sub(remove_len).max(line_start);
    input.update(cx, |input, cx| {
        input.set_selected_range(line_start..(line_start + remove_len), cx);
        input.replace(SharedString::default(), window, cx);
        input.set_selected_range(new_caret..new_caret, cx);
    });
}
