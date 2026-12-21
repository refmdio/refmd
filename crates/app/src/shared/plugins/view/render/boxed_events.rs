//! Interactive event handlers attached to boxed elements in [`PluginView`]:
//! click/dblclick, pointer/wheel/resize, keyboard shortcuts, drag & drop, and
//! visibility observers.

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::super::helpers::*;
use super::super::{Dragged, PluginView};
use super::boxed::BoxElement;
use crate::shared::plugins::markup::Element;

fn mouse_button_name(button: MouseButton) -> &'static str {
    match button {
        MouseButton::Left => "left",
        MouseButton::Right => "right",
        MouseButton::Middle => "middle",
        _ => "other",
    }
}

impl PluginView {
    pub(super) fn attach_click_handlers<E: BoxElement>(
        &self,
        mut container: E,
        element: &Element,
        id: &str,
        events: &[String],
        data_value: &Value,
        cx: &mut Context<Self>,
    ) -> E {
        let clickable = events.iter().any(|event| event == "click") || element.tag == "summary";
        if clickable {
            let focus = self.focus_handle(id, cx);
            let target = id.to_owned();
            let keyed = id.to_owned();
            let click_val = data_value.clone();
            let key_val = data_value.clone();
            container = container
                .track_focus(&focus)
                .when(element.attribute("role").is_none(), |this| {
                    this.role(Role::Button)
                })
                .cursor_pointer()
                .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                    this.event_with_modifiers(
                        &target,
                        "click",
                        click_val.clone(),
                        modifiers_list(&event.modifiers()),
                        cx,
                    );
                }))
                .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                        this.event_with_modifiers(
                            &keyed,
                            "click",
                            key_val.clone(),
                            modifiers_list(&event.keystroke.modifiers),
                            cx,
                        );
                        cx.stop_propagation();
                    }
                }));
        }
        if events.iter().any(|event| event == "dblclick") {
            let target = id.to_owned();
            let dbl_val = data_value.clone();
            container = container.on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                if event.click_count() == 2 {
                    this.event_with_modifiers(
                        &target,
                        "dblclick",
                        dbl_val.clone(),
                        modifiers_list(&event.modifiers()),
                        cx,
                    );
                }
            }));
        }
        container
    }

    /// Generic element-local pointer, resize, and wheel events
    /// (`pointerdown`, `pointermove`, `pointerup`, `wheel`, `resize`),
    /// usable by any plugin for interactive 2D surfaces, timelines,
    /// diagrams, or custom controls.
    pub(super) fn attach_pointer_and_resize_handlers<E: BoxElement>(
        &self,
        mut container: E,
        id: &str,
        clickable: bool,
        events: &[String],
        data_value: &Value,
        cx: &mut Context<Self>,
    ) -> E {
        let wants_pdown = events.iter().any(|e| e == "pointerdown");
        let wants_pmove = events.iter().any(|e| e == "pointermove");
        let wants_pup = events.iter().any(|e| e == "pointerup");
        let wants_wheel = events.iter().any(|e| e == "wheel");
        let wants_resize = events.iter().any(|e| e == "resize");
        if !(wants_pdown || wants_pmove || wants_pup || wants_wheel || wants_resize) {
            return container;
        }
        let bounds_map = self.trigger_bounds.clone();
        let measured_id = id.to_owned();
        let reported_sizes = self.reported_sizes.clone();
        let resize_view = cx.entity().downgrade();
        if container.style().position.is_none() {
            container = container.relative();
        }
        container = container.child(
            canvas(
                |_, _, _| {},
                move |bounds, _, _, cx| {
                    Self::record_trigger_bounds(&bounds_map, &measured_id, bounds);
                    if wants_resize {
                        let w = f32::from(bounds.size.width);
                        let h = f32::from(bounds.size.height);
                        if w > 1.0 && h > 1.0 {
                            let rounded = (w.round() as i32, h.round() as i32);
                            let changed = {
                                let mut sizes = reported_sizes.borrow_mut();
                                let prev = sizes.get(&measured_id).copied();
                                if prev != Some(rounded) {
                                    sizes.insert(measured_id.clone(), rounded);
                                    true
                                } else {
                                    false
                                }
                            };
                            if changed {
                                let target = measured_id.clone();
                                let view = resize_view.clone();
                                cx.defer(move |cx| {
                                    let _ = view.update(cx, |this, cx| {
                                        this.event(
                                            &target,
                                            "resize",
                                            json!({ "width": w, "height": h }),
                                            cx,
                                        );
                                    });
                                });
                            }
                        }
                    }
                },
            )
            .absolute()
            .size_full(),
        );
        if wants_pdown {
            container = self.attach_pointer_down(container, id, clickable, data_value, cx);
        }
        if wants_pmove {
            container = self.attach_pointer_move(container, id, wants_pup, cx);
        }
        if wants_pup {
            container = self.attach_pointer_up(container, id, cx);
        }
        if wants_wheel {
            container = self.attach_wheel_handler(container, id, cx);
        }
        container
    }

    fn attach_pointer_down<E: BoxElement>(
        &self,
        mut container: E,
        id: &str,
        clickable: bool,
        data_value: &Value,
        cx: &mut Context<Self>,
    ) -> E {
        let focus = self.focus_handle(id, cx);
        if !clickable {
            container = container.track_focus(&focus);
        }
        for btn in [MouseButton::Left, MouseButton::Middle, MouseButton::Right] {
            let target = id.to_owned();
            let bounds_read = self.trigger_bounds.clone();
            let val_extra = data_value.clone();
            let focus_on_down = focus.clone();
            container = container.on_mouse_down(
                btn,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    window.focus(&focus_on_down, cx);
                    this.pointer_active = true;
                    let bounds = bounds_read
                        .borrow()
                        .get(&target)
                        .copied()
                        .unwrap_or_default();
                    let mut payload = json!({
                        "x": f32::from(event.position.x - bounds.origin.x),
                        "y": f32::from(event.position.y - bounds.origin.y),
                        "width": f32::from(bounds.size.width),
                        "height": f32::from(bounds.size.height),
                        "button": mouse_button_name(event.button),
                        "click_count": event.click_count,
                    });
                    if !val_extra.is_null() {
                        payload["value"] = val_extra.clone();
                    }
                    this.event_with_modifiers(
                        &target,
                        "pointerdown",
                        payload,
                        modifiers_list(&event.modifiers),
                        cx,
                    );
                    cx.stop_propagation();
                }),
            );
        }
        container
    }

    fn attach_pointer_move<E: BoxElement>(
        &self,
        container: E,
        id: &str,
        wants_pup: bool,
        cx: &mut Context<Self>,
    ) -> E {
        let target = id.to_owned();
        let bounds_read = self.trigger_bounds.clone();
        container.on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
            if !this.pointer_active {
                return;
            }
            let bounds = bounds_read
                .borrow()
                .get(&target)
                .copied()
                .unwrap_or_default();
            if event.pressed_button.is_none() {
                this.pointer_active = false;
                if wants_pup {
                    let payload = json!({
                        "x": f32::from(event.position.x - bounds.origin.x),
                        "y": f32::from(event.position.y - bounds.origin.y),
                        "width": f32::from(bounds.size.width),
                        "height": f32::from(bounds.size.height),
                        "button": "left",
                    });
                    this.event_with_modifiers(
                        &target,
                        "pointerup",
                        payload,
                        modifiers_list(&event.modifiers),
                        cx,
                    );
                }
                return;
            }
            let payload = json!({
                "x": f32::from(event.position.x - bounds.origin.x),
                "y": f32::from(event.position.y - bounds.origin.y),
                "width": f32::from(bounds.size.width),
                "height": f32::from(bounds.size.height),
                "button": event.pressed_button.map(mouse_button_name),
            });
            this.event_with_modifiers(
                &target,
                "pointermove",
                payload,
                modifiers_list(&event.modifiers),
                cx,
            );
        }))
    }

    fn attach_pointer_up<E: BoxElement>(
        &self,
        mut container: E,
        id: &str,
        cx: &mut Context<Self>,
    ) -> E {
        for btn in [MouseButton::Left, MouseButton::Middle, MouseButton::Right] {
            let target = id.to_owned();
            let bounds_read = self.trigger_bounds.clone();
            let target_out = id.to_owned();
            let bounds_out = self.trigger_bounds.clone();
            container = container
                .on_mouse_up(
                    btn,
                    cx.listener(move |this, event: &MouseUpEvent, _, cx| {
                        if !this.pointer_active {
                            return;
                        }
                        this.pointer_active = false;
                        let bounds = bounds_read
                            .borrow()
                            .get(&target)
                            .copied()
                            .unwrap_or_default();
                        let payload = json!({
                            "x": f32::from(event.position.x - bounds.origin.x),
                            "y": f32::from(event.position.y - bounds.origin.y),
                            "width": f32::from(bounds.size.width),
                            "height": f32::from(bounds.size.height),
                            "button": mouse_button_name(event.button),
                        });
                        this.event_with_modifiers(
                            &target,
                            "pointerup",
                            payload,
                            modifiers_list(&event.modifiers),
                            cx,
                        );
                        cx.stop_propagation();
                    }),
                )
                .on_mouse_up_out(
                    btn,
                    cx.listener(move |this, event: &MouseUpEvent, _, cx| {
                        if !this.pointer_active {
                            return;
                        }
                        this.pointer_active = false;
                        let bounds = bounds_out
                            .borrow()
                            .get(&target_out)
                            .copied()
                            .unwrap_or_default();
                        let payload = json!({
                            "x": f32::from(event.position.x - bounds.origin.x),
                            "y": f32::from(event.position.y - bounds.origin.y),
                            "width": f32::from(bounds.size.width),
                            "height": f32::from(bounds.size.height),
                            "button": mouse_button_name(event.button),
                        });
                        this.event_with_modifiers(
                            &target_out,
                            "pointerup",
                            payload,
                            modifiers_list(&event.modifiers),
                            cx,
                        );
                    }),
                );
        }
        container
    }

    fn attach_wheel_handler<E: BoxElement>(
        &self,
        container: E,
        id: &str,
        cx: &mut Context<Self>,
    ) -> E {
        let target = id.to_owned();
        let bounds_read = self.trigger_bounds.clone();
        container.on_scroll(cx.listener(move |this, event: &ScrollEvent, _, cx| {
            let bounds = bounds_read
                .borrow()
                .get(&target)
                .copied()
                .unwrap_or_default();
            let delta = event.delta.pixel_delta(px(20.));
            let payload = json!({
                "x": f32::from(event.position.x - bounds.origin.x),
                "y": f32::from(event.position.y - bounds.origin.y),
                "width": f32::from(bounds.size.width),
                "height": f32::from(bounds.size.height),
                "dx": f32::from(delta.x),
                "dy": f32::from(delta.y),
            });
            this.event_with_modifiers(
                &target,
                "wheel",
                payload,
                modifiers_list(&event.modifiers),
                cx,
            );
            cx.stop_propagation();
        }))
    }

    pub(super) fn attach_key_handlers<E: BoxElement>(
        &self,
        container: E,
        element: &Element,
        id: &str,
        cx: &mut Context<Self>,
    ) -> E {
        let keys: Vec<String> = element.words("data-keys").map(str::to_owned).collect();
        if keys.is_empty() {
            return container;
        }
        let focus = self.focus_handle(id, cx);
        let target = id.to_owned();
        container.track_focus(&focus).on_key_down(cx.listener(
            move |this, event: &KeyDownEvent, _, cx| {
                let pressed = key_name(&event.keystroke);
                // N20: Never allow any fullscreen plugin view to hijack
                // Escape and trap the user inside fullscreen.
                if this.place == "fullscreen" && pressed.eq_ignore_ascii_case("escape") {
                    return;
                }
                if keys.iter().any(|key| key.eq_ignore_ascii_case(&pressed)) {
                    this.event_with_modifiers(
                        &target,
                        "key",
                        pressed.into(),
                        modifiers_list(&event.keystroke.modifiers),
                        cx,
                    );
                    cx.stop_propagation();
                }
            },
        ))
    }

    pub(super) fn attach_drag_handler<E: BoxElement>(
        &self,
        mut container: E,
        element: &Element,
        id: &str,
        cx: &mut Context<Self>,
    ) -> (E, Option<(String, String)>) {
        if element.attribute("draggable") != Some("true") {
            return (container, None);
        }
        let Some(kind) = element.attribute("data-drag") else {
            return (container, None);
        };
        let dragged = Dragged {
            view: cx.entity_id(),
            id: id.to_owned(),
            kind: kind.to_owned(),
            label: element
                .text()
                .trim()
                .chars()
                .take(60)
                .collect::<String>()
                .into(),
        };
        container = container.on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()));
        let lazy_drag_menu = self
            .structural_index
            .drop_kinds
            .contains(kind)
            .then(|| (kind.to_owned(), id.to_owned()));
        (container, lazy_drag_menu)
    }

    pub(super) fn attach_drop_handler<E: BoxElement>(
        &self,
        container: E,
        element: &Element,
        id: &str,
        cx: &mut Context<Self>,
    ) -> E {
        let Some(kinds) = element.attribute("data-drop") else {
            return container;
        };
        let kinds: Vec<String> = kinds.split_ascii_whitespace().map(str::to_owned).collect();
        let free = kinds.iter().any(|kind| kind == "free");
        let target = id.to_owned();
        let view_id = cx.entity_id();
        let children_bounds = self.drop_children.clone();
        let target_bounds = self.drop_bounds.clone();
        let measured_target = id.to_owned();
        let target_bounds_in = self.drop_bounds.clone();
        container
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, _, _| {
                        target_bounds_in
                            .borrow_mut()
                            .insert(measured_target.clone(), bounds);
                    },
                )
                .absolute()
                .size_full(),
            )
            .relative()
            .on_drop(cx.listener(move |this, dragged: &Dragged, window, cx| {
                if dragged.view != view_id || !kinds.contains(&dragged.kind) {
                    return;
                }
                let pointer = window.mouse_position();
                let value = if free {
                    let origin = target_bounds
                        .borrow()
                        .get(&target)
                        .map_or(point(px(0.), px(0.)), |bounds| bounds.origin);
                    json!({
                        "drag": dragged.id,
                        "x": f32::from(pointer.x - origin.x),
                        "y": f32::from(pointer.y - origin.y),
                    })
                } else {
                    // Among its children, not what measures it.
                    let own = target_bounds.borrow().get(&target).copied();
                    let index = children_bounds.borrow().get(&target).map_or(0, |bounds| {
                        bounds
                            .iter()
                            .filter(|child| {
                                Some(**child) != own
                                    && child.size.height > px(0.)
                                    && child.center().y < pointer.y
                            })
                            .count()
                    });
                    json!({ "drag": dragged.id, "index": index })
                };
                this.event_with_modifiers(
                    &target,
                    "drop",
                    value,
                    modifiers_list(&window.modifiers()),
                    cx,
                );
            }))
    }

    pub(super) fn attach_visibility_observer<E: BoxElement>(
        &self,
        container: E,
        id: &str,
        events: &[String],
        cx: &mut Context<Self>,
    ) -> E {
        if !events.iter().any(|event| event == "visible") {
            return container;
        }
        let target = id.to_owned();
        let view = cx.entity().downgrade();
        container.child(
            canvas(
                |_, _, _| {},
                move |_, _, _, cx| {
                    let target = target.clone();
                    view.update(cx, |this, cx| this.became_visible(&target, cx))
                        .ok();
                },
            )
            .size(px(0.)),
        )
    }
}
