//! Floating popover rendering and trigger-bounds tracking for [`super::PluginView`].

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::*;

use super::caches::hash_of;
use super::render::{FlowOpts, RenderCtx};
use super::{BASE_FONT, MAX_TRIGGER_BOUNDS, PluginView};
use crate::shared::theme_values::Display as CssDisplay;

impl PluginView {
    /// Records a trigger element's painted bounds with a strict entry cap.
    pub(super) fn record_trigger_bounds(
        map: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
        key: &str,
        bounds: Bounds<Pixels>,
    ) {
        let mut m = map.borrow_mut();
        if !m.contains_key(key) && m.len() >= MAX_TRIGGER_BOUNDS {
            m.clear();
        }
        m.insert(key.to_owned(), bounds);
    }

    /// Updates focus-driven `data-hover` popover state (`docs/plugins.md`, 5.7).
    pub(super) fn update_focus_popover(&mut self, window: &Window, cx: &App) {
        let active_focus_hover: Option<(String, String, Bounds<Pixels>)> = {
            let focus_map = self.focus.borrow();
            let bounds_map = self.trigger_bounds.borrow();
            let check_triggers = |triggers: &[(String, String)]| {
                triggers.iter().find_map(|(trigger_id, pop_id)| {
                    let handle = focus_map.get(trigger_id)?;
                    if !handle.contains_focused(window, cx) {
                        return None;
                    }
                    self.popover_for(pop_id)?;
                    let bounds = bounds_map.get(trigger_id).copied().unwrap_or_default();
                    Some((pop_id.clone(), trigger_id.clone(), bounds))
                })
            };
            check_triggers(&self.structural_index.hover_triggers).or_else(|| {
                self.vlists
                    .row_overlay
                    .by_row
                    .values()
                    .find_map(|idx| check_triggers(&idx.hover_triggers))
            })
        };
        match active_focus_hover {
            Some((pop_id, tk, bounds)) => {
                if self.dismissed_focus_popover.as_deref() == Some(tk.as_str()) {
                    self.focus_popover = None;
                } else {
                    self.focus_popover = Some((pop_id, tk, bounds));
                }
            }
            None => {
                self.focus_popover = None;
                self.dismissed_focus_popover = None;
            }
        }
    }

    /// Renders an active click-opened or hover/focus-opened floating `popover`
    /// above the view beside its trigger via GPUI `deferred(anchored(...))`,
    /// strictly clamped in size and stripped of CSS positioning so untrusted
    /// plugins cannot spoof or occlude host window chrome (C10 / N20).
    pub(super) fn render_active_popover(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (is_click_open, popover_id, trigger_key, fallback) =
            if let Some((id, tk, bounds)) = &self.open_popover {
                (true, id.clone(), tk.clone(), *bounds)
            } else if let Some((id, tk, bounds)) = &self.hovered_popover {
                (false, id.clone(), tk.clone(), *bounds)
            } else if let Some((id, tk, bounds)) = &self.focus_popover {
                (false, id.clone(), tk.clone(), *bounds)
            } else {
                return None;
            };
        let element = self.popover_for(&popover_id)?.clone();
        let trigger = self
            .trigger_bounds
            .borrow()
            .get(&trigger_key)
            .copied()
            .unwrap_or(fallback);
        let mut steps = Vec::with_capacity(8);
        let mut path = vec![usize::MAX - 1, hash_of(&popover_id) as usize];
        steps.push(self.step(&element, &path, true, true));
        let style = self.style_of(&steps, BASE_FONT, cx);
        let font = style
            .font_size
            .or(style.font_size_em.map(|em| em * BASE_FONT))
            .unwrap_or(BASE_FONT);
        let flex = matches!(style.display, Some(CssDisplay::Flex | CssDisplay::Grid));
        let mut rctx = RenderCtx::new(&mut steps, &mut path, font, false, None);
        let children = self.flow_in(
            &element.children,
            FlowOpts {
                items: flex,
                skip_summary: false,
            },
            &mut rctx,
            cx,
        );
        let mut refinement = StyleRefinement::default();
        crate::shared::theme_parts::refine(&mut refinement, &style, cx);
        // Strip positioning overrides so plugin CSS cannot escape the anchor.
        refinement.position = None;
        refinement.inset = Default::default();
        let (view_w, view_h) = self.size.get();
        let max_w = view_w.clamp(240., 480.);
        let max_h = view_h.clamp(200., 420.);
        let theme = cx.theme();
        let mut card = div()
            .id(SharedString::from(format!(
                "{}:popover:{popover_id}",
                self.id
            )))
            .test_support()
            .occlude()
            .p_2()
            .rounded(theme.radius)
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .shadow_md()
            .role(Role::Dialog)
            .children(children);
        card.style().refine(&refinement);
        // Enforce hard dimension & clip bounds AFTER CSS refinement so no
        // untrusted popover can occlude host chrome (C10 / N20).
        card = card
            .max_w(px(max_w))
            .max_h(px(max_h))
            .overflow_hidden()
            .track_focus(&self.popover_focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape"
                    && (this.open_popover.is_some()
                        || this.hovered_popover.is_some()
                        || this.focus_popover.is_some())
                {
                    if let Some((_, tk, _)) = this.focus_popover.take() {
                        this.dismissed_focus_popover = Some(tk);
                    }
                    this.open_popover = None;
                    this.hovered_popover = None;
                    cx.stop_propagation();
                    cx.notify();
                }
            }));
        if is_click_open {
            let trigger_rect = trigger;
            card =
                card.on_mouse_down_out(cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    if trigger_rect.size.width > px(0.)
                        && trigger_rect.size.height > px(0.)
                        && trigger_rect.contains(&event.position)
                    {
                        return;
                    }
                    if this.open_popover.is_some() {
                        this.open_popover = None;
                        cx.notify();
                    }
                }));
        }
        let anchor_pos = if trigger.size.width > px(0.) || trigger.size.height > px(0.) {
            point(trigger.origin.x, trigger.bottom() + px(4.))
        } else {
            trigger.origin
        };
        Some(
            deferred(
                anchored()
                    .position(anchor_pos)
                    .snap_to_window_with_margin(px(8.))
                    .child(card),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }
}
