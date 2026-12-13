//! Interactive and media controls (buttons, inputs, canvas, SVG, Markdown, lists, clocks) for [`PluginView`].

use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, Textarea};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::text::{TextView, TextViewState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::helpers::*;
use super::{
    CachedListRow, ControlState, Field, FieldState, InteractiveStyles, MAX_LIST_ROW_ELEMENTS,
    MarkdownEntry, PluginView, PluginViewEvent, Step, cached_inline_svg, hash_of, marks_regex,
};
use crate::shared::plugins::markup::{self, Element, Node};
use crate::shared::theme_style::States;

impl PluginView {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn button(
        &self,
        element: &Element,
        element_id: ElementId,
        styles: InteractiveStyles,
        steps: &mut Vec<Step>,
        path: &mut Vec<usize>,
        font: f32,
        pre: bool,
        scroll_ctx: Option<&ScrollHandle>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let InteractiveStyles {
            base: refinement,
            hover,
            active,
        } = styles;
        let id = element.id().unwrap_or_default().to_owned();
        let children = self.flow_as_with(
            &element.children,
            steps,
            path,
            font,
            pre,
            true,
            scroll_ctx,
            cx,
        );
        let label = element
            .attribute("aria-label")
            .or(element.attribute("title"))
            .map(str::to_owned)
            .unwrap_or_else(|| element.text().trim().to_owned());
        let disabled = element.has("disabled");
        let tooltip_text = element
            .attribute("title")
            .map(|t| SharedString::from(t.to_owned()));
        // A button that opens a menu is the client's menu button.
        if let Some(items) = element
            .attribute("popovertarget")
            .and_then(|target| self.menu_for(target))
            .cloned()
        {
            let view = cx.entity().downgrade();
            let mut button = Button::new(element_id)
                .ghost()
                .children(children)
                .disabled(disabled)
                .accessibility_label(SharedString::from(label));
            if let Some(tip) = tooltip_text {
                button = button.tooltip(tip);
            }
            button.style().refine(&refinement);
            return button
                .dropdown_menu(move |menu, _, _| fill_menu(menu, &items, &view))
                .into_any_element();
        }
        let popover_target = element
            .attribute("popovertarget")
            .filter(|target| self.popover_for(target).is_some())
            .map(str::to_owned);
        let hover_target = element
            .attribute("data-hover")
            .filter(|target| self.popover_for(target).is_some())
            .map(str::to_owned);
        let ring = cx.theme().ring;
        let mut control = div()
            .id(element_id)
            .test_support()
            .flex()
            .items_center()
            .justify_center()
            .gap(px(4.))
            .role(Role::Button)
            .aria_label(SharedString::from(label))
            .children(children);
        if let Some(tip) = tooltip_text {
            control = control.tooltip(move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
            });
        }
        control.style().refine(&refinement);
        if let Some(hover) = hover.filter(|_| !disabled) {
            control = control.hover(move |style| style.refined(hover.clone()));
        }
        if let Some(active) = active.filter(|_| !disabled) {
            control = control.active(move |style| style.refined(active.clone()));
        }
        // Measure trigger bounds when this button opens or hovers a floating popover.
        let trigger_key = if popover_target.is_some() || hover_target.is_some() {
            let key = if !id.is_empty() {
                id.clone()
            } else {
                format!("btn:{}", hash_of(&path))
            };
            let bounds_map = self.trigger_bounds.clone();
            let measured = key.clone();
            control = control.relative().child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, _, _| {
                        Self::record_trigger_bounds(&bounds_map, &measured, bounds);
                    },
                )
                .absolute()
                .size_full(),
            );
            Some(key)
        } else {
            None
        };
        if let (Some(hover_id), Some(tk)) = (hover_target, trigger_key.clone()) {
            let bounds_map = self.trigger_bounds.clone();
            let tk_hover = tk.clone();
            control = control.on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                if *hovered {
                    let bounds = bounds_map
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
            }));
        }
        if disabled {
            return control.into_any_element();
        }
        if let Some(pop_id) = popover_target {
            let bounds_map = self.trigger_bounds.clone();
            let tk = trigger_key.unwrap_or_default();
            let pop_key_id = pop_id.clone();
            let bounds_map_key = bounds_map.clone();
            let tk_key = tk.clone();
            let focus = if !id.is_empty() {
                Some(self.focus_handle(&id, cx))
            } else {
                None
            };
            if let Some(focus) = focus {
                control = control
                    .track_focus(&focus)
                    .focus_visible(move |style| style.border_color(ring));
            }
            return control
                .cursor_pointer()
                .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                    if this
                        .open_popover
                        .as_ref()
                        .is_some_and(|(open, _, _)| open == &pop_id)
                    {
                        this.open_popover = None;
                    } else {
                        let bounds = bounds_map
                            .borrow()
                            .get(&tk)
                            .copied()
                            .unwrap_or_else(|| Bounds::new(event.position(), Size::default()));
                        this.hovered_popover = None;
                        this.open_popover = Some((pop_id.clone(), tk.clone(), bounds));
                        window.focus(&this.popover_focus, cx);
                    }
                    cx.notify();
                }))
                .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                        if this
                            .open_popover
                            .as_ref()
                            .is_some_and(|(open, _, _)| open == &pop_key_id)
                        {
                            this.open_popover = None;
                        } else {
                            let bounds = bounds_map_key
                                .borrow()
                                .get(&tk_key)
                                .copied()
                                .unwrap_or_default();
                            this.hovered_popover = None;
                            this.open_popover = Some((pop_key_id.clone(), tk_key.clone(), bounds));
                            window.focus(&this.popover_focus, cx);
                        }
                        cx.stop_propagation();
                        cx.notify();
                    }
                }))
                .into_any_element();
        }
        if id.is_empty() {
            return control.into_any_element();
        }
        let focus = self.focus_handle(&id, cx);
        let form = (element.attribute("type") == Some("submit"))
            .then(|| self.form_for(&id).map(str::to_owned))
            .flatten();
        // A submit button submits its form, as Enter in its fields does.
        // `data-action="attach"` is gated to editable document-bound views so
        // untrusted sidebar/dialog/read-only views cannot trigger file picks.
        let is_attach = element.attribute("data-action") == Some("attach")
            && self.place == "document"
            && self.document.is_some()
            && self.editable;
        let button_value: Option<String> = element
            .attribute("value")
            .or_else(|| element.attribute("data-value"))
            .map(str::to_owned);
        let pressed = id.clone();
        let activate = move |this: &mut Self, mods: Vec<String>, cx: &mut Context<Self>| {
            if is_attach {
                cx.emit(PluginViewEvent::AttachRequest {
                    target: pressed.clone(),
                });
                return;
            }
            match &form {
                Some(form) => {
                    let payload = button_value.clone().unwrap_or_else(|| pressed.clone());
                    this.event_with_modifiers(form, "submit", Value::String(payload), mods, cx);
                }
                None => {
                    let payload = button_value
                        .clone()
                        .map(Value::String)
                        .unwrap_or(Value::Null);
                    this.event_with_modifiers(&pressed, "click", payload, mods, cx);
                }
            }
        };
        let keyed = activate.clone();
        control
            .track_focus(&focus)
            .focus_visible(move |style| style.border_color(ring))
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                activate(this, modifiers_list(&event.modifiers()), cx)
            }))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                    keyed(this, modifiers_list(&event.keystroke.modifiers), cx);
                    cx.stop_propagation();
                }
            }))
            .into_any_element()
    }

    pub(super) fn input(
        &self,
        element: &Element,
        refinement: StyleRefinement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(id) = element.id().map(str::to_owned) else {
            return div().into_any_element();
        };
        let kind = element.attribute("type").unwrap_or("text");
        let label = element
            .id()
            .and_then(|id| self.label_for(id))
            .map(str::to_owned)
            .unwrap_or_else(|| accessible_name_indexed(element, &self.structural_index.labels));
        if matches!(kind, "checkbox" | "radio") {
            let markup_checked = element.has("checked");
            let checked = self
                .checked
                .get(&id)
                .map(|state| state.local)
                .unwrap_or(markup_checked);
            let target = id.clone();
            let radio = kind == "radio";
            let group = element.attribute("name").map(str::to_owned);
            let mut checkbox = Checkbox::new(SharedString::from(format!("{}:{id}", self.id)))
                .checked(checked)
                .disabled(element.has("disabled"))
                .label(SharedString::from(label))
                .on_click(cx.listener(move |this, value: &bool, _, cx| {
                    let value = if radio { true } else { *value };
                    if radio && let Some(group) = &group {
                        this.ensure_index();
                        let others = this.radio_group_for(group);
                        for other in others {
                            this.checked
                                .entry(other)
                                .and_modify(|state| state.local = false)
                                .or_insert_with(|| ControlState {
                                    local: false,
                                    in_flight: None,
                                    synced: false,
                                });
                        }
                    }
                    this.checked
                        .entry(target.clone())
                        .and_modify(|state| state.local = value)
                        .or_insert_with(|| ControlState {
                            local: value,
                            in_flight: None,
                            synced: markup_checked,
                        });
                    this.event(&target, "change", value.into(), cx);
                }));
            checkbox.style().refine(&refinement);
            return checkbox.into_any_element();
        }
        let Some(Field {
            state: FieldState::Line(state),
            ..
        }) = self.fields.get(&id)
        else {
            return div().into_any_element();
        };
        let mut field = div()
            .id(SharedString::from(format!("plugin-{id}")))
            .test_support()
            .child(
                Input::new(state)
                    .appearance(false)
                    .disabled(element.has("disabled"))
                    .aria_label(SharedString::from(label)),
            );
        field.style().refine(&refinement);
        field.into_any_element()
    }

    pub(super) fn textarea(
        &self,
        element: &Element,
        refinement: StyleRefinement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(id) = element.id().map(str::to_owned) else {
            return div().into_any_element();
        };
        let Some(Field {
            state: FieldState::Area(state),
            ..
        }) = self.fields.get(&id)
        else {
            return div().into_any_element();
        };
        let rows = element
            .attribute("rows")
            .and_then(|rows| rows.parse::<f32>().ok())
            .unwrap_or(3.)
            .clamp(1., 40.);
        let label = element
            .id()
            .and_then(|id| self.label_for(id))
            .map(str::to_owned)
            .unwrap_or_else(|| accessible_name_indexed(element, &self.structural_index.labels));
        let theme = cx.theme();
        let mut field = div()
            .id(SharedString::from(format!("plugin-{id}")))
            .test_support()
            .child(
                Textarea::new(state)
                    .accessibility_id(SharedString::from(format!("plugin-{id}")))
                    .appearance(false)
                    .h(rems(rows * 1.5))
                    .aria_label(SharedString::from(label)),
            );
        field.style().refine(&refinement);
        if self.file_drop_active && self.editable {
            field = field
                .rounded(theme.radius)
                .border_2()
                .border_dashed()
                .border_color(theme.primary)
                .bg(theme.primary.opacity(0.06));
        }
        field.into_any_element()
    }

    pub(super) fn select(
        &self,
        element: &Element,
        element_id: ElementId,
        refinement: StyleRefinement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(id) = element.id().map(str::to_owned) else {
            return div().into_any_element();
        };
        let options: Vec<(String, String)> = element
            .children
            .iter()
            .filter_map(|child| match child {
                Node::Element(option) if option.tag == "option" => Some((
                    option
                        .attribute("value")
                        .map(str::to_owned)
                        .unwrap_or_else(|| option.text()),
                    option.text().trim().to_owned(),
                )),
                _ => None,
            })
            .collect();
        let markup_current = select_markup_value(element, &options);
        let current = self
            .selects
            .get(&id)
            .map(|state| state.local.clone())
            .unwrap_or_else(|| markup_current.clone());
        let shown = options
            .iter()
            .find(|(value, _)| *value == current)
            .map(|(_, label)| label.clone())
            .unwrap_or_default();
        let disabled = element.has("disabled");
        let view = cx.entity().downgrade();
        let mut button = Button::new(element_id)
            .disabled(disabled)
            .label(SharedString::from(shown))
            .icon(IconName::ChevronDown)
            .accessibility_label(SharedString::from(
                element
                    .id()
                    .and_then(|id| self.label_for(id))
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        accessible_name_indexed(element, &self.structural_index.labels)
                    }),
            ));
        if let Some(tip) = element.attribute("title") {
            button = button.tooltip(SharedString::from(tip.to_owned()));
        }
        button.style().refine(&refinement);
        button
            .dropdown_menu(move |mut menu, _, _| {
                for (value, label) in options.clone() {
                    let view = view.clone();
                    let target = id.clone();
                    let fallback_synced = markup_current.clone();
                    let checked = value == current;
                    menu = menu.item(PopupMenuItem::new(label).checked(checked).on_click(
                        move |_, _, cx| {
                            view.update(cx, |this, cx| {
                                this.selects
                                    .entry(target.clone())
                                    .and_modify(|state| state.local = value.clone())
                                    .or_insert_with(|| ControlState {
                                        local: value.clone(),
                                        in_flight: None,
                                        synced: fallback_synced.clone(),
                                    });
                                this.event(&target, "change", value.clone().into(), cx);
                            })
                            .ok();
                        },
                    ));
                }
                menu
            })
            .into_any_element()
    }

    pub(super) fn canvas(
        &self,
        element: &Element,
        element_id: ElementId,
        refinement: StyleRefinement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = element
            .id()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{element_id:?}"));
        let shapes_attr = element.attribute("shapes").unwrap_or("shapes");
        let shapes = self
            .data
            .get(shapes_attr)
            .map(crate::shared::plugins::canvas::parse_shapes)
            .unwrap_or_default();
        let board_mode = element.attribute("nodes").is_some();
        let nodes = element
            .attribute("nodes")
            .and_then(|attr| self.data.get(attr))
            .map(crate::shared::plugins::canvas::parse_nodes)
            .unwrap_or_default();
        let edges = element
            .attribute("edges")
            .and_then(|attr| self.data.get(attr))
            .map(crate::shared::plugins::canvas::parse_edges)
            .unwrap_or_default();
        let editable = element
            .attribute("editable")
            .map(|v| v != "false" && v != "0")
            .unwrap_or(self.editable);
        let tools = crate::shared::plugins::canvas::parse_tools(element.attribute("tools"));
        let target = element.id().map(str::to_owned);
        let board = crate::shared::plugins::canvas::BoardSnapshot {
            nodes,
            edges,
            shapes,
        };
        let revision = self.data_revision;
        let in_flight = self.sending || !self.queue.is_empty();
        let link_view = cx.entity().downgrade();
        let on_link: crate::shared::plugins::canvas::LinkHandler =
            Arc::new(move |url: &str, window: &mut Window, cx: &mut App| {
                let url = url.to_owned();
                link_view
                    .update(cx, |this, cx| this.follow_markdown(&url, window, cx))
                    .ok();
            });
        let entity = {
            let mut canvases = self.canvases.borrow_mut();
            if let Some((existing, _)) = canvases.get(&key) {
                let existing = existing.clone();
                drop(canvases);
                if !in_flight {
                    existing.update(cx, |canvas, cx| {
                        canvas.sync_board(board_mode, editable, revision, board, tools, cx)
                    });
                }
                existing
            } else {
                let entity = cx.new(|cx| {
                    crate::shared::plugins::canvas::PluginCanvas::new_board(
                        board_mode, editable, revision, board, tools, on_link, cx,
                    )
                });
                let sub = cx.subscribe(&entity, move |this, _, event, cx| {
                    let Some(target) = &target else {
                        return;
                    };
                    match event {
                        crate::shared::plugins::canvas::CanvasEvent::Shapes {
                            added,
                            changed,
                            removed,
                        } => {
                            this.event(
                                target,
                                "shapes",
                                json!({
                                    "added": added,
                                    "changed": changed,
                                    "removed": removed,
                                }),
                                cx,
                            );
                        }
                        crate::shared::plugins::canvas::CanvasEvent::Board {
                            nodes,
                            edges,
                            shapes,
                        } => {
                            this.event(
                                target,
                                "board",
                                json!({
                                    "nodes": nodes,
                                    "edges": edges,
                                    "shapes": shapes,
                                }),
                                cx,
                            );
                        }
                        crate::shared::plugins::canvas::CanvasEvent::OpenDocument(doc) => {
                            this.event(target, "open-file", Value::String(doc.clone()), cx);
                        }
                        crate::shared::plugins::canvas::CanvasEvent::RequestAddFile {
                            pos,
                            force_open,
                        } => {
                            let val = match pos {
                                Some((x, y)) => {
                                    json!({ "x": x, "y": y, "force_open": force_open })
                                }
                                None => json!({ "force_open": force_open }),
                            };
                            this.event(target, "request-add-file", val, cx);
                        }
                    }
                });
                canvases.insert(key, (entity.clone(), sub));
                entity
            }
        };
        let mut wrapper = div().id(element_id).size_full().child(entity);
        wrapper.style().refine(&refinement);
        wrapper.into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn details(
        &self,
        element: &Element,
        element_id: ElementId,
        refinement: StyleRefinement,
        steps: &mut Vec<Step>,
        path: &mut Vec<usize>,
        font: f32,
        pre: bool,
        scroll_ctx: Option<&ScrollHandle>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = element
            .id()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{element_id:?}"));
        let markup_open = element.has("open");
        let open = self
            .details_open
            .get(&key)
            .map(|state| state.local)
            .unwrap_or(markup_open);
        let summary_idx = element
            .children
            .iter()
            .position(|child| matches!(child, Node::Element(summary) if summary.tag == "summary"));
        let summary_children: Vec<AnyElement> = match summary_idx {
            Some(idx) => {
                if let Node::Element(summary) = &element.children[idx] {
                    path.push(idx);
                    let rendered =
                        self.flow_with(&summary.children, steps, path, font, pre, scroll_ctx, cx);
                    path.pop();
                    rendered
                } else {
                    Vec::new()
                }
            }
            None => Vec::new(),
        };
        let rest_children: Vec<AnyElement> = if open {
            self.flow_details_body(&element.children, steps, path, font, pre, scroll_ctx, cx)
        } else {
            Vec::new()
        };
        let toggled = key.clone();
        let tells =
            element.words("data-events").any(|word| word == "toggle") && element.id().is_some();
        let summary_label = summary_idx
            .and_then(|idx| match &element.children[idx] {
                Node::Element(summary) => Some(summary.text().trim().to_owned()),
                _ => None,
            })
            .unwrap_or_default();
        let mut container = div().id(element_id);
        container.style().refine(&refinement);
        container
            .child(
                div()
                    .id(SharedString::from(format!("{}:summary:{key}", self.id)))
                    .flex()
                    .items_center()
                    .gap_1()
                    .cursor_pointer()
                    .role(Role::Button)
                    .aria_expanded(open)
                    .aria_label(SharedString::from(summary_label))
                    .child(
                        gpui_kit::component::Icon::new(if open {
                            gpui_kit::assets::IconName::ChevronDown
                        } else {
                            gpui_kit::assets::IconName::ChevronRight
                        })
                        .size(px(14.)),
                    )
                    .children(summary_children)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let now = !this
                            .details_open
                            .get(&toggled)
                            .map(|state| state.local)
                            .unwrap_or(open);
                        this.details_open
                            .entry(toggled.clone())
                            .and_modify(|state| {
                                state.local = now;
                                if !tells {
                                    state.synced = now;
                                }
                            })
                            .or_insert_with(|| ControlState {
                                local: now,
                                in_flight: None,
                                synced: if tells { markup_open } else { now },
                            });
                        if tells {
                            this.event(&toggled, "toggle", now.into(), cx);
                        }
                        cx.notify();
                    })),
            )
            .when(open, |this| this.children(rest_children))
            .into_any_element()
    }

    pub(super) fn image(
        &self,
        element: &Element,
        element_id: ElementId,
        refinement: StyleRefinement,
    ) -> AnyElement {
        let source = element.attribute("src").unwrap_or_default();
        let alt = element.attribute("alt").unwrap_or_default().to_owned();
        let image = crate::shared::links::content_image(source);
        let mut drawn = match image {
            Some(image) => div().child(img(image).max_w_full()),
            None => div().child(SharedString::from(alt.clone())),
        };
        if let Some(width) = element
            .attribute("width")
            .and_then(|value| value.parse::<f32>().ok())
        {
            drawn = drawn.w(px(width));
        }
        if let Some(height) = element
            .attribute("height")
            .and_then(|value| value.parse::<f32>().ok())
        {
            drawn = drawn.h(px(height));
        }
        drawn.style().refine(&refinement);
        drawn
            .id(element_id)
            .role(Role::Image)
            .aria_label(SharedString::from(alt))
            .into_any_element()
    }

    pub(super) fn inline_svg(
        &self,
        element: &Element,
        element_id: ElementId,
        refinement: StyleRefinement,
    ) -> AnyElement {
        let markup = element.attribute("markup").unwrap_or_default();
        let Some((image, width, height)) = cached_inline_svg(markup) else {
            return div().into_any_element();
        };
        let mut drawn = div()
            .w(px(width))
            .h(px(height))
            .child(img(image).size_full());
        drawn.style().refine(&refinement);
        let label = element.attribute("aria-label").map(str::to_owned);
        drawn
            .id(element_id)
            .when_some(label, |this, label| {
                this.role(Role::Image).aria_label(label)
            })
            .into_any_element()
    }

    /// Markdown drawn as the client draws documents, with text matching
    /// `marks` drawn as links that send `click` with the text (section 5.7).
    pub(super) fn markdown(
        &self,
        element: &Element,
        element_id: ElementId,
        refinement: StyleRefinement,
        steps: &mut Vec<Step>,
        font: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let text = element.text();
        let can_wikilink = self.can_resolve_wikilinks();
        let can_attachments = self.can_render_document_attachments();
        let has_checkbox_events = self.editable
            && element.words("data-events").any(|word| word == "checkbox")
            && element.id().is_some();
        let has_dblclick =
            element.words("data-events").any(|word| word == "dblclick") && element.id().is_some();
        let marks_pattern = element
            .attribute("marks")
            .filter(|pattern| pattern.len() <= 1024);
        let flags = u8::from(can_wikilink) | (u8::from(can_attachments) << 1);
        let key = format!("{element_id:?}");
        // Made anew when fonts or attachment images were added since.
        let generation = crate::shared::late_fonts::generation(cx)
            .wrapping_mul(31)
            .wrapping_add(self.attachment_generation);
        let (source, state, marked) = {
            let mut markdowns = self.markdowns.borrow_mut();
            if let Some(entry) = markdowns.get(&key)
                && entry.raw_text == text
                && entry.marks_pattern.as_deref() == marks_pattern
                && entry.flags == flags
                && entry.made == generation
            {
                (
                    entry.source.clone(),
                    entry.state.clone(),
                    entry.marked.clone(),
                )
            } else {
                let marks = marks_pattern.and_then(marks_regex);
                let step1 = if can_wikilink {
                    wikilink_links(&text)
                } else {
                    text.clone()
                };
                let source = match &marks {
                    Some(marks) => mark_links(&step1, marks),
                    None => step1,
                };
                let (state, marked) = match markdowns.get(&key) {
                    Some(entry) if entry.source == source && entry.made == generation => {
                        (entry.state.clone(), entry.marked.clone())
                    }
                    Some(entry) if entry.made == generation => {
                        let state = entry.state.clone();
                        state.update(cx, |state, cx| state.set_text(&source, cx));
                        (state, None)
                    }
                    _ => (
                        cx.new(|cx| TextViewState::markdown(&source, cx).selectable(true)),
                        None,
                    ),
                };
                markdowns.insert(
                    key.clone(),
                    MarkdownEntry {
                        raw_text: text,
                        marks_pattern: marks_pattern.map(str::to_owned),
                        flags,
                        source: source.clone(),
                        state: state.clone(),
                        marked: marked.clone(),
                        made: generation,
                    },
                );
                (source, state, marked)
            }
        };
        // Marked text takes the background of its class, once the text's
        // parse has landed.
        if marks_pattern.is_some() && marked.as_deref() != Some(source.as_str()) {
            let rendered = state.read(cx).rendered_text();
            if rendered.source() == source {
                steps.push(Step {
                    tag: "span".into(),
                    attributes: element
                        .attribute("mark-class")
                        .map(|class| vec![("class".to_owned(), class.to_owned())])
                        .unwrap_or_default(),
                    states: States::NONE,
                });
                let style = self.style_of(steps, font, cx);
                steps.pop();
                if let Some(crate::shared::theme_values::Background::Color(background)) =
                    style.background
                {
                    let highlights: Vec<gpui_kit::component::text::RangeHighlight> =
                        mark_ranges(&source)
                            .into_iter()
                            .filter_map(|range| {
                                Some(gpui_kit::component::text::RangeHighlight::new(
                                    rendered.range_for_source(range)?,
                                    background,
                                ))
                            })
                            .collect();
                    state.update(cx, |state, cx| {
                        let _ = state.set_range_highlights(highlights, cx);
                    });
                }
                if let Some(entry) = self.markdowns.borrow_mut().get_mut(&key) {
                    entry.marked = Some(source.clone());
                }
            }
        }
        let target = element.id().map(str::to_owned);
        let checkbox_target = target.clone();
        let dblclick_target = target.clone();
        let view = cx.entity().downgrade();
        let checkbox_view = view.clone();
        let granted_view = view.clone();
        let attachment_images = self.attachment_images.clone();
        let mut container = div().id(element_id);
        container.style().refine(&refinement);
        if has_dblclick && let Some(target_id) = dblclick_target {
            container = container.on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    if event.click_count == 2 {
                        this.event_with_modifiers(
                            &target_id,
                            "dblclick",
                            Value::Null,
                            modifiers_list(&event.modifiers),
                            cx,
                        );
                    }
                }),
            );
        }
        let mut text_view = TextView::new(&state)
            .on_link_click(move |url, _, window, cx| {
                if let Some(index) = url.strip_prefix(MARK_LINK) {
                    let Some(target) = target.clone() else {
                        return;
                    };
                    let matched = index.to_owned();
                    let mods = modifiers_list(&window.modifiers());
                    view.update(cx, |this, cx| {
                        this.event_with_modifiers(
                            &target,
                            "click",
                            unmark(&matched).into(),
                            mods,
                            cx,
                        )
                    })
                    .ok();
                    return;
                }
                let url = url.to_string();
                granted_view
                    .update(cx, |this, cx| this.follow_markdown(&url, window, cx))
                    .ok();
            })
            .image_source(move |uri| {
                if can_attachments
                    && let Some(key) = crate::shared::preview::attachment_key(uri.as_ref())
                    && let Ok(map) = attachment_images.lock()
                    && let Some(image) = map.get(key).cloned()
                {
                    return ImageSource::Image(image);
                }
                crate::shared::links::image_source(uri)
            })
            .link_tooltip(crate::shared::links::hover_tooltip);
        if has_checkbox_events && let Some(checkbox_target) = checkbox_target {
            let checkbox_source = source.clone();
            text_view = text_view.on_task_toggle(move |event, _, cx| {
                if let Some(idx) = task_index_at(&checkbox_source, event.marker_range().start) {
                    checkbox_view
                        .update(cx, |this, cx| {
                            this.event(
                                &checkbox_target,
                                "checkbox",
                                json!({ "index": idx, "checked": event.checked() }),
                                cx,
                            )
                        })
                        .ok();
                }
            });
        }
        container.child(text_view).into_any_element()
    }

    /// A long list, drawn as it is scrolled: its template filled with each
    /// visible item via GPUI's virtualized `list()` backed by [`ListStore`]
    /// (`Rc<Vec<Value>>`, key-diff `splice`, and LRU key-scoped row caches).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn list(
        &self,
        element: &Element,
        element_id: ElementId,
        refinement: StyleRefinement,
        steps: &[Step],
        path: &[usize],
        font: f32,
        pre: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // Forbid recursive nested `<refmd-list>` inside list rows.
        if self.in_list_row.get() {
            return div().into_any_element();
        }
        let Some(id) = element.id().map(str::to_owned) else {
            return div().into_any_element();
        };
        let path_attr = element.attribute("items").unwrap_or_default();
        let key_field = element.attribute("key").unwrap_or("id");
        let template = element.attribute("template").unwrap_or_default().to_owned();
        // Ensure a bounded `ListStore` exists (populated on `answer()` /
        // `update_list()`, or lazily if `<refmd-list>` was inserted via a
        // partial markup update).
        let state = {
            let mut stores = self.list_stores.borrow_mut();
            let store = stores
                .entry(id.clone())
                .or_insert_with(|| Self::build_list_store(path_attr, key_field, &self.data));
            store.state.clone()
        };
        let view = cx.entity().downgrade();
        let base_steps = steps.to_vec();
        let base_path = path.to_vec();
        let list_id = id.clone();
        let mut container = div()
            .id(element_id)
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_hidden();
        container.style().refine(&refinement);
        container
            .child(
                list(state, move |index, window, cx| {
                    let mut row_steps = base_steps.clone();
                    let mut row_path = base_path.clone();
                    view.update(cx, |this, cx| {
                        this.list_item(
                            &list_id,
                            index,
                            &template,
                            &mut row_steps,
                            &mut row_path,
                            font,
                            pre,
                            window,
                            cx,
                        )
                    })
                    .unwrap_or_else(|_| div().into_any_element())
                })
                .size_full()
                .min_h(px(100.)),
            )
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn list_item(
        &mut self,
        list_id: &str,
        index: usize,
        template: &str,
        steps: &mut Vec<Step>,
        path: &mut Vec<usize>,
        font: f32,
        pre: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some((items_rc, item_key, item_hash)) =
            self.list_stores.borrow().get(list_id).and_then(|store| {
                let key = store.keys.get(index)?.clone();
                let hash = *store.item_hashes.get(index)?;
                Some((store.items.clone(), key, hash))
            })
        else {
            return div().into_any_element();
        };
        let Some(item) = items_rc.get(index) else {
            return div().into_any_element();
        };
        // Scope path by stable `(list_id, item_key)` so prepending or inserting
        // items never invalidates anonymous `<refmd-markdown>` / `<details>`
        // identities inside unaffected rows.
        let stable_slot = hash_of(&(list_id, &item_key)) as usize;
        path.push(stable_slot);
        let lang = crate::i18n::current().tag();
        let (parent_ctx, parent_hash) = self.parent_list_context();
        let fingerprint = hash_of(&(
            index,
            item_hash,
            hash_of(&template),
            hash_of(&lang),
            hash_of(&self.theme),
            parent_hash,
        ));
        let cached_nodes: Option<Rc<Vec<Node>>> = {
            let mut stores = self.list_stores.borrow_mut();
            if let Some(store) = stores.get_mut(list_id)
                && let Some(cached) = store.row_cache.get(&item_key)
                && cached.fingerprint == fingerprint
            {
                let nodes = cached.nodes.clone();
                store.touch_lru(&item_key);
                Some(nodes)
            } else {
                None
            }
        };
        let nodes: Rc<Vec<Node>> = if let Some(nodes) = cached_nodes {
            nodes
        } else {
            let theme = crate::shared::plugins::view_theme(cx);
            let html = match self.templates.fill_list_item(
                template,
                &parent_ctx,
                item,
                index,
                lang,
                &theme,
            ) {
                Ok(html) => html,
                Err(error) => {
                    self.note([format!("the list template {template} failed: {error}")]);
                    return div().into_any_element();
                }
            };
            let mut parse_report = Vec::new();
            let parsed = markup::parse(&html, &mut parse_report);
            if !parse_report.is_empty() {
                self.note(parse_report);
            }
            if markup::count(&parsed) > MAX_LIST_ROW_ELEMENTS {
                self.note([format!(
                    "a row of list {list_id:?} exceeded {MAX_LIST_ROW_ELEMENTS} elements"
                )]);
                return div().into_any_element();
            }
            let mut row_index = StructuralIndex::default();
            let mut idx_path = path.clone();
            row_index.compile_fragment(&parsed, &self.id, None, &mut idx_path);
            if row_index.has_virtual_list {
                self.note([format!(
                    "nested <refmd-list> inside row of list {list_id:?} is not supported"
                )]);
            }
            let row_index = Rc::new(row_index);
            self.row_overlay
                .insert(list_id, &item_key, row_index.clone());
            self.sync_row_controls(list_id, &item_key, &parsed, &row_index, window, cx);
            let nodes_rc = Rc::new(parsed);
            let evicted = self
                .list_stores
                .borrow_mut()
                .get_mut(list_id)
                .map(|store| {
                    store.insert_row_cache(
                        item_key.clone(),
                        CachedListRow {
                            fingerprint,
                            nodes: nodes_rc.clone(),
                        },
                    )
                })
                .unwrap_or_default();
            for old_key in evicted {
                self.cleanup_evicted_list_row(&(list_id.to_owned(), old_key), window, cx);
            }
            nodes_rc
        };
        let was_in_row = self.in_list_row.replace(true);
        let rendered = self.flow_with(&nodes, steps, path, font, pre, None, cx);
        self.in_list_row.set(was_in_row);
        div().w_full().children(rendered).into_any_element()
    }

    /// A timer or a clock, drawn by the client each second.
    pub(super) fn clock(&self, element: &Element, refinement: StyleRefinement) -> AnyElement {
        let now = now_millis();
        let format = element.attribute("format").unwrap_or("%H:%M:%S");
        let text = if element.tag == "refmd-clock" {
            crate::shared::plugins::template::format_local(now, format)
        } else if let Some(until) = element
            .attribute("until")
            .and_then(|v| v.parse::<i64>().ok())
        {
            elapsed((until - now).max(0), format)
        } else if let Some(from) = element
            .attribute("from")
            .and_then(|v| v.parse::<i64>().ok())
        {
            elapsed((now - from).max(0), format)
        } else {
            String::new()
        };
        let mut drawn = div().child(text);
        drawn.style().refine(&refinement);
        drawn.into_any_element()
    }
}
