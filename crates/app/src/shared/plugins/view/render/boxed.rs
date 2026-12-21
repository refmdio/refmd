//! Generic box/container rendering for [`PluginView`]: child flow, list
//! markers, semantic roles, popovers, scroll tracking, and context menus.

use gpui_kit::component::menu::{ContextMenuExt, PopupMenuItem};
use gpui_kit::*;
use serde_json::{Value, json};

use super::super::helpers::*;
use super::super::{InteractiveStyles, PluginView, hash_of};
use super::RenderCtx;
use super::flow::FlowOpts;
use crate::shared::plugins::markup::{Element, Node};
use crate::shared::theme_style::PartStyle;
use crate::shared::theme_values::{Display as CssDisplay, ListStyle};

/// Element abstraction covering both `Stateful<Div>` (production) and
/// `Observed<Stateful<Div>>` (under `test-support`).
pub(super) trait BoxElement:
    Styled
    + ParentElement
    + InteractiveElement
    + StatefulInteractiveElement
    + ContextMenuExt
    + IntoElement
    + Sized
    + 'static
{
}

impl<T> BoxElement for T where
    T: Styled
        + ParentElement
        + InteractiveElement
        + StatefulInteractiveElement
        + ContextMenuExt
        + IntoElement
        + 'static
{
}

/// Styled metadata for a generic box rendered by [`PluginView::boxed_in`].
pub(super) struct BoxSpec<'a> {
    pub(super) element_id: ElementId,
    pub(super) styles: InteractiveStyles,
    pub(super) style: &'a PartStyle,
    pub(super) li_ordinal: usize,
}

impl PluginView {
    /// A box: a container element, with its events, dragging, dropping,
    /// context menu, and list marker.
    pub(super) fn boxed_in(
        &self,
        element: &Element,
        spec: BoxSpec<'_>,
        rctx: &mut RenderCtx<'_>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let BoxSpec {
            element_id,
            styles,
            style,
            li_ordinal,
        } = spec;
        let id = element.id().map(str::to_owned);
        let flex = matches!(style.display, Some(CssDisplay::Flex | CssDisplay::Grid));
        let scroll_x = matches!(
            style.overflow_x,
            Some(crate::shared::theme_values::Overflow::Scroll)
        );
        let scroll_y = matches!(
            style.overflow_y,
            Some(crate::shared::theme_values::Overflow::Scroll)
        );
        let own_scroll = (scroll_y || scroll_x)
            .then(|| id.as_deref().map(|id| self.scroll_handle(id)))
            .flatten();
        let parent_scroll = rctx.scroll_ctx;
        let child_scroll = if scroll_y {
            own_scroll.as_ref().or(parent_scroll)
        } else {
            parent_scroll
        };
        let font = rctx.font;
        let pre = rctx.pre;
        let mut children = {
            let mut child_ctx = rctx.child(font, pre, child_scroll);
            let opts = FlowOpts {
                items: flex,
                skip_summary: false,
            };
            self.flow_in(&element.children, opts, &mut child_ctx, cx)
        };
        self.prepend_list_marker(element, rctx.steps, font, li_ordinal, &mut children, cx);

        let mut container =
            self.build_box_container(element, element_id, id.as_deref(), styles, style);
        let events: Vec<String> = element.words("data-events").map(str::to_owned).collect();
        let data_value: Value = element
            .attribute("data-value")
            .map(|v| Value::String(v.to_owned()))
            .unwrap_or(Value::Null);
        // Its content is inside it, before what measures it.
        container = container.children(children);

        // Hover & focus-triggered floating popover (`data-hover="<popover-id>"`).
        container = self.attach_hover_popover(container, element, id.as_deref(), rctx.path, cx);

        // Deferred context menu configuration so drag + drop + visible +
        // context_menu all compose without early returns.
        let mut custom_menu_items: Option<Vec<Option<(String, String)>>> = None;
        let mut lazy_drag_menu: Option<(String, String)> = None;

        if let Some(id) = id.as_deref() {
            container = self.attach_scroll_behavior(
                container,
                id,
                (scroll_x, scroll_y),
                own_scroll,
                parent_scroll,
                cx,
            );
            let clickable = events.iter().any(|event| event == "click") || element.tag == "summary";
            container =
                self.attach_click_handlers(container, element, id, &events, &data_value, cx);
            container = self.attach_pointer_and_resize_handlers(
                container,
                id,
                clickable,
                &events,
                &data_value,
                cx,
            );
            container = self.attach_key_handlers(container, element, id, cx);
            (container, lazy_drag_menu) = self.attach_drag_handler(container, element, id, cx);
            container = self.attach_drop_handler(container, element, id, cx);
            // A context menu of its own.
            if element.has("data-context")
                && let Some(menu) = element.children.iter().find_map(|child| match child {
                    Node::Element(menu) if menu.tag == "refmd-menu" => Some(menu),
                    _ => None,
                })
            {
                custom_menu_items = Some(menu_items(menu));
            }
            container = self.attach_visibility_observer(container, id, &events, cx);
        }

        self.wrap_context_menu(container, custom_menu_items, lazy_drag_menu, cx)
    }

    fn prepend_list_marker(
        &self,
        element: &Element,
        steps: &[super::super::Step],
        font: f32,
        li_ordinal: usize,
        children: &mut Vec<AnyElement>,
        cx: &App,
    ) {
        if element.tag == "li" && steps.len() >= 2 {
            let parent_style = self.style_of(&steps[..steps.len() - 1], font, cx);
            match parent_style.list_style {
                Some(ListStyle::Disc) => children.insert(
                    0,
                    div().flex_none().w(px(14.)).child("•").into_any_element(),
                ),
                Some(ListStyle::Decimal) => {
                    let number = li_ordinal.max(1);
                    children.insert(
                        0,
                        div()
                            .flex_none()
                            .min_w(px(18.))
                            .child(format!("{number}."))
                            .into_any_element(),
                    );
                }
                _ => {}
            }
        }
    }

    fn build_box_container(
        &self,
        element: &Element,
        element_id: ElementId,
        id: Option<&str>,
        styles: InteractiveStyles,
        style: &PartStyle,
    ) -> impl BoxElement + use<> {
        let InteractiveStyles {
            base: refinement,
            hover,
            active,
        } = styles;
        // The children of a drop target are measured, so that a drop lands
        // among them.
        let mut base = div();
        if let (Some(target), true) = (id, element.has("data-drop")) {
            let children_bounds = self.drop_children.clone();
            let measured = target.to_owned();
            base = base.on_children_prepainted(move |bounds, _, _| {
                children_bounds
                    .borrow_mut()
                    .insert(measured.clone(), bounds);
            });
        }
        let mut container = base.id(element_id).test_support();
        if element.tag == "li" && style.display.is_none() {
            container = container.flex().flex_row().gap(px(4.));
        }
        container.style().refine(&refinement);
        if let Some(hover) = hover {
            container = container.hover(move |style| style.refined(hover.clone()));
        }
        if let Some(active) = active {
            container = container.active(move |style| style.refined(active.clone()));
        }
        // Headings and lists are what they are to screen readers.
        container = match element.tag.as_str() {
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => container.role(Role::Heading),
            "ul" | "ol" => container.role(Role::List),
            "li" => container.role(Role::ListItem),
            _ => container,
        };
        if let Some(role) = element.attribute("role").and_then(role_of) {
            container = container.role(role);
        }
        if let Some(label) = element.attribute("aria-label") {
            container = container.aria_label(SharedString::from(label.to_owned()));
        }
        if let Some(title) = element.attribute("title") {
            let title = SharedString::from(title.to_owned());
            container = container.tooltip(move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(title.clone()).build(window, cx)
            });
        }
        container
    }

    fn attach_hover_popover<E: BoxElement>(
        &self,
        mut container: E,
        element: &Element,
        id: Option<&str>,
        path: &[usize],
        cx: &mut Context<Self>,
    ) -> E {
        let Some(hover_id) = element
            .attribute("data-hover")
            .filter(|target| self.popover_for(target).is_some())
            .map(str::to_owned)
        else {
            return container;
        };
        let tk = id
            .map(str::to_owned)
            .unwrap_or_else(|| format!("hover:{}", hash_of(&path)));
        let bounds_map = self.trigger_bounds.clone();
        let measured = tk.clone();
        let bounds_read = self.trigger_bounds.clone();
        let tk_hover = tk.clone();
        if let Some(id) = id {
            let focus = self.focus_handle(id, cx);
            container = container.track_focus(&focus);
        }
        if container.style().position.is_none() {
            container = container.relative();
        }
        container
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, _, _| {
                        Self::record_trigger_bounds(&bounds_map, &measured, bounds);
                    },
                )
                .absolute()
                .size_full(),
            )
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                if *hovered {
                    let bounds = bounds_read
                        .borrow()
                        .get(&tk_hover)
                        .copied()
                        .unwrap_or_default();
                    this.hovered_popover = Some((hover_id.clone(), tk_hover.clone(), bounds));
                    cx.notify();
                } else if this
                    .hovered_popover
                    .as_ref()
                    .is_some_and(|(open, _, _)| open == &hover_id)
                {
                    this.hovered_popover = None;
                    cx.notify();
                }
            }))
    }

    fn attach_scroll_behavior<E: BoxElement>(
        &self,
        mut container: E,
        id: &str,
        scroll_axes: (bool, bool),
        own_scroll: Option<ScrollHandle>,
        scroll_ctx: Option<&ScrollHandle>,
        cx: &mut Context<Self>,
    ) -> E {
        let (scroll_x, scroll_y) = scroll_axes;
        // One-shot `scroll` update targeting this element in its real
        // enclosing scroll container (nested `overflow-y: scroll` or root).
        if self.wanted_scroll.as_deref() == Some(id) {
            self.scroll_matched_this_frame.set(true);
            if let Some(scroll_handle) = scroll_ctx.cloned() {
                let view = cx.entity().downgrade();
                let target_id = id.to_owned();
                if container.style().position.is_none() {
                    container = container.relative();
                }
                container = container.child(
                    canvas(
                        |_, _, _| {},
                        move |bounds, _, _, cx| {
                            let container_bounds = scroll_handle.bounds();
                            let current = scroll_handle.offset();
                            let delta_y = bounds.origin.y - container_bounds.origin.y;
                            let next_y = (current.y - delta_y).min(px(0.));
                            scroll_handle.set_offset(point(current.x, next_y));
                            let target_id = target_id.clone();
                            view.update(cx, |this, cx| {
                                if this.wanted_scroll.as_deref() == Some(target_id.as_str()) {
                                    this.wanted_scroll = None;
                                    cx.notify();
                                }
                            })
                            .ok();
                        },
                    )
                    .absolute()
                    .size_full(),
                );
            } else {
                // No scrollable ancestor is attached (e.g. non-`fills` dialog
                // or unscrollable pane); mark unmatched so `render()` clears it.
                self.scroll_matched_this_frame.set(false);
            }
        }
        // Scrolling (x, y, or both), kept by identifier.
        if let Some(handle) = own_scroll {
            if scroll_x && scroll_y {
                container = container.overflow_scroll().track_scroll(&handle);
            } else if scroll_y {
                container = container.overflow_y_scroll().track_scroll(&handle);
            } else if scroll_x {
                container = container.overflow_x_scroll().track_scroll(&handle);
            }
        }
        container
    }

    fn wrap_context_menu<E: BoxElement>(
        &self,
        container: E,
        custom_menu_items: Option<Vec<Option<(String, String)>>>,
        lazy_drag_menu: Option<(String, String)>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if custom_menu_items.is_none() && lazy_drag_menu.is_none() {
            return container.into_any_element();
        }
        let view = cx.entity().downgrade();
        container
            .context_menu(move |mut popup, _, cx| {
                if let Some(items) = &custom_menu_items {
                    popup = fill_menu(popup, items, &view);
                }
                if let Some((kind, moved)) = &lazy_drag_menu {
                    let destinations = view
                        .read_with(cx, |this, _| this.destinations(kind, moved))
                        .unwrap_or_default();
                    if !destinations.is_empty() {
                        if custom_menu_items.is_some() {
                            popup = popup.separator();
                        }
                        for (target, index, label) in destinations {
                            let view = view.clone();
                            let moved = moved.clone();
                            popup =
                                popup.item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
                                    view.update(cx, |this, cx| {
                                        this.event(
                                            &target,
                                            "drop",
                                            json!({ "drag": moved, "index": index }),
                                            cx,
                                        )
                                    })
                                    .ok();
                                }));
                        }
                    }
                }
                popup
            })
            .into_any_element()
    }
}
