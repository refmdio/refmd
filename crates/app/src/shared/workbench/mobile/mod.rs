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

mod chrome;
mod format;
mod sheets;
mod tabs;

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::Button;
use gpui_kit::component::{Icon, h_flex, v_flex};

use super::*;
use crate::shared::commands::Command;
use crate::shared::shell::{MobileSheet, MobileSwipe, SwipeAxis};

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

/// Viewport geometry and keyboard state for rendering the narrow (mobile) shell.
#[derive(Clone, Copy)]
pub(super) struct MobileShellViewport {
    pub(super) width: Pixels,
    pub(super) inset_top: Pixels,
    pub(super) inset_bottom: Pixels,
    pub(super) keyboard_open: bool,
}

impl<B: Hooks> Workbench<B> {
    /// Renders the complete narrow (mobile) workbench layout.
    pub(super) fn render_mobile_shell(
        &self,
        main: AnyElement,
        viewport: MobileShellViewport,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let MobileShellViewport {
            width: viewport_width,
            inset_top,
            inset_bottom,
            keyboard_open,
        } = viewport;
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

        let drawer_overlay =
            self.render_mobile_drawer_overlay(drawer_width, inset_top, inset_bottom, window, cx);
        let pull_indicator =
            self.render_mobile_pull_down_indicator(left_open, right_open, ribbon_open, cx);
        let show_editor_toolbar =
            keyboard_open && !left_open && !right_open && self.can_format_active(cx);

        v_flex()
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
            })
            .into_any_element()
    }

    /// Slide-over left or right drawer overlay with dimmed scrim and live
    /// horizontal drag tracking.
    fn render_mobile_drawer_overlay(
        &self,
        drawer_width: Pixels,
        inset_top: Pixels,
        inset_bottom: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let left_open = self.sidebar_open;
        let right_open = !left_open && self.shell.right_open;
        let drawer_w_f32 = f32::from(drawer_width).max(1.);
        let horiz_dx = self
            .shell
            .mobile_swipe
            .filter(|swipe| swipe.horizontal_eligible && swipe.axis == Some(SwipeAxis::Horizontal))
            .map(|swipe| f32::from(swipe.current.x - swipe.start.x))
            .unwrap_or(0.);

        let show_left_drawer = left_open || (!right_open && horiz_dx > 0.);
        let show_right_drawer = !show_left_drawer && (right_open || (!left_open && horiz_dx < 0.));

        if show_left_drawer {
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
        }
    }

    /// Pull-down Quick Action indicator shown while pulling down from the top
    /// of the mobile content stage.
    fn render_mobile_pull_down_indicator(
        &self,
        left_open: bool,
        right_open: bool,
        ribbon_open: bool,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let swipe = self.shell.mobile_swipe?;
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
    }
}
