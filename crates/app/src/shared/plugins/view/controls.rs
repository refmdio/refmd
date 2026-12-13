//! Interactive and media controls (buttons, inputs, canvas, SVG, Markdown, lists, clocks) for [`PluginView`].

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
    ControlState, Field, FieldState, InteractiveStyles, MarkdownEntry, PluginView, PluginViewEvent,
    Step, cached_inline_svg, hash_of, marks_regex,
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
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let InteractiveStyles {
            base: refinement,
            hover,
            active,
        } = styles;
        let id = element.id().unwrap_or_default().to_owned();
        let children = self.flow_as_with(&element.children, steps, path, font, pre, true, cx);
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
            .and_then(|target| self.structural_index.menus.get(target))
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
        if id.is_empty() || disabled {
            return control.into_any_element();
        }
        let focus = self.focus_handle(&id, cx);
        let form = (element.attribute("type") == Some("submit"))
            .then(|| self.structural_index.forms.get(&id).cloned())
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
        let activate = move |this: &mut Self, cx: &mut Context<Self>| {
            if is_attach {
                cx.emit(PluginViewEvent::AttachRequest {
                    target: pressed.clone(),
                });
                return;
            }
            match &form {
                Some(form) => {
                    let payload = button_value.clone().unwrap_or_else(|| pressed.clone());
                    this.event(form, "submit", Value::String(payload), cx);
                }
                None => {
                    let payload = button_value
                        .clone()
                        .map(Value::String)
                        .unwrap_or(Value::Null);
                    this.event(&pressed, "click", payload, cx);
                }
            }
        };
        let keyed = activate.clone();
        control
            .track_focus(&focus)
            .focus_visible(move |style| style.border_color(ring))
            .on_click(cx.listener(move |this, _, _, cx| activate(this, cx)))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                    keyed(this, cx);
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
        let label = accessible_name_indexed(element, &self.structural_index.labels);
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
                        let others = this
                            .structural_index
                            .radio_groups
                            .get(group)
                            .cloned()
                            .unwrap_or_default();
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
        let label = accessible_name_indexed(element, &self.structural_index.labels);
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
            .accessibility_label(SharedString::from(accessible_name_indexed(
                element,
                &self.structural_index.labels,
            )));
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
                    let rendered = self.flow_with(&summary.children, steps, path, font, pre, cx);
                    path.pop();
                    rendered
                } else {
                    Vec::new()
                }
            }
            None => Vec::new(),
        };
        let rest_children: Vec<AnyElement> = if open {
            self.flow_details_body(&element.children, steps, path, font, pre, cx)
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
        let official_doc = self.is_official_document_view();
        let has_checkbox_events = self.editable
            && element.words("data-events").any(|word| word == "checkbox")
            && element.id().is_some();
        let has_dblclick =
            element.words("data-events").any(|word| word == "dblclick") && element.id().is_some();
        let marks_pattern = element
            .attribute("marks")
            .filter(|pattern| pattern.len() <= 1024);
        let flags = u8::from(official_doc);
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
                let step1 = if official_doc {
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
                        this.event(&target_id, "dblclick", Value::Null, cx);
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
                    view.update(cx, |this, cx| {
                        this.event(&target, "click", unmark(&matched).into(), cx)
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
                if official_doc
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
    /// item it shows (section 5.7).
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
        let Some(id) = element.id().map(str::to_owned) else {
            return div().into_any_element();
        };
        let path_attr = element.attribute("items").unwrap_or_default();
        let items: Vec<Value> = self
            .data
            .pointer(&format!("/{}", path_attr.replace('.', "/")))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let template = element.attribute("template").unwrap_or_default().to_owned();
        let state = self
            .lists
            .borrow_mut()
            .entry(id.clone())
            .or_insert_with(|| ListState::new(items.len(), ListAlignment::Top, px(400.)))
            .clone();
        if state.item_count() != items.len() {
            state.reset(items.len());
        }
        let view = cx.entity().downgrade();
        let base_steps = steps.to_vec();
        let base_path = path.to_vec();
        let list_id = id.clone();
        let revision = self.data_revision;
        let mut container = div().id(element_id).flex().flex_col();
        container.style().refine(&refinement);
        container
            .child(
                list(state, move |index, _, cx| {
                    let item = items.get(index).cloned().unwrap_or(Value::Null);
                    let mut row_steps = base_steps.clone();
                    let mut row_path = base_path.clone();
                    row_path.push(index);
                    view.update(cx, |this, cx| {
                        this.list_item(
                            &list_id,
                            index,
                            revision,
                            &template,
                            item,
                            &mut row_steps,
                            &mut row_path,
                            font,
                            pre,
                            cx,
                        )
                    })
                    .unwrap_or_else(|_| div().into_any_element())
                })
                .flex_grow(1.)
                .min_h(px(100.)),
            )
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn list_item(
        &mut self,
        list_id: &str,
        index: usize,
        revision: u64,
        template: &str,
        item: Value,
        steps: &mut Vec<Step>,
        path: &mut Vec<usize>,
        font: f32,
        pre: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lang = crate::i18n::current().tag();
        let cache_key = (
            list_id.to_owned(),
            index,
            revision,
            hash_of(&template),
            hash_of(&lang),
            hash_of(&self.theme),
        );
        let nodes = if let Some(cached) = self.list_item_cache.borrow().get(&cache_key) {
            cached.clone()
        } else {
            let data = json!({ "item": item });
            let theme = crate::shared::plugins::view_theme(cx);
            let Ok(html) = self.templates.fill(template, &data, lang, &theme) else {
                return div().into_any_element();
            };
            let parsed = markup::parse(&html, &mut Vec::new());
            let mut cache = self.list_item_cache.borrow_mut();
            if cache.len() >= 512 {
                cache.clear();
            }
            cache.insert(cache_key, parsed.clone());
            parsed
        };
        div()
            .children(self.flow_with(&nodes, steps, path, font, pre, cx))
            .into_any_element()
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
