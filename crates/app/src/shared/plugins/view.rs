//! Plugin views (docs/plugins.md, section 5.8): trees of components that a
//! plugin returns as JSON, drawn with the client's own components, whose
//! controls send `view.event` and are replaced by the view the plugin
//! returns. A view shows in a dialog, in a pane beside the editor, or as a
//! document of a plugin-defined type; the last two belong to a document,
//! which their requests give the plugin.

use std::collections::HashMap;
use std::sync::Arc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::label::Label;
use gpui_kit::component::text::TextView;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use refmd_plugins::sanitize::sanitize_svg;
use serde_json::{Value, json};

use super::Host;
pub use super::localized;

/// The width diagrams and images are drawn for.
pub const RENDER_WIDTH: u32 = 720;

/// The intrinsic size of an SVG, from its `width` and `height` or its
/// `viewBox`, limited to the render width.
pub fn svg_size(svg: &str) -> (f32, f32) {
    let head = &svg[..svg.find('>').unwrap_or(svg.len())];
    let attribute = |name: &str| -> Option<&str> {
        let start = head.find(&format!(" {name}=\""))? + name.len() + 3;
        let end = head[start..].find('"')? + start;
        Some(&head[start..end])
    };
    let number = |text: &str| -> Option<f32> {
        text.trim_end_matches("px")
            .trim()
            .parse::<f32>()
            .ok()
            .filter(|value| *value > 0.)
    };
    let view_box = attribute("viewBox").and_then(|text| {
        let parts: Vec<f32> = text
            .split([' ', ','])
            .filter(|part| !part.is_empty())
            .filter_map(|part| part.parse().ok())
            .collect();
        (parts.len() == 4).then(|| (parts[2], parts[3]))
    });
    let (mut width, mut height) = match (
        attribute("width").and_then(number),
        attribute("height").and_then(number),
    ) {
        (Some(width), Some(height)) => (width, height),
        _ => view_box.unwrap_or((RENDER_WIDTH as f32, 200.)),
    };
    let limit = RENDER_WIDTH as f32;
    if width > limit {
        height *= limit / width;
        width = limit;
    }
    (width.max(1.), height.max(1.))
}

/// The element identifier of a control.
pub fn control_id(control: &str) -> SharedString {
    format!("plugin-{control}").into()
}

pub enum PluginViewEvent {
    /// The plugin changed documents or data.
    Wrote,
}

/// The state of an input field: one line, or several.
#[derive(Clone)]
enum FieldState {
    Line(Entity<InputState>),
    Area(Entity<TextareaState>),
}

impl FieldState {
    fn value(&self, cx: &App) -> String {
        match self {
            Self::Line(state) => state.read(cx).value().to_string(),
            Self::Area(state) => state.read(cx).value().to_string(),
        }
    }

    fn focused(&self, window: &Window, cx: &App) -> bool {
        match self {
            Self::Line(state) => state.focus_handle(cx).is_focused(window),
            Self::Area(state) => state.focus_handle(cx).is_focused(window),
        }
    }

    fn set_value(&self, value: String, window: &mut Window, cx: &mut App) {
        match self {
            Self::Line(state) => state.update(cx, |state, cx| state.set_value(value, window, cx)),
            Self::Area(state) => state.update(cx, |state, cx| state.set_value(value, window, cx)),
        }
    }
}

struct Field {
    state: FieldState,
    /// The text last sent to the plugin or received from it.
    sent: String,
    _subscription: Subscription,
}

pub struct PluginView {
    host: Host,
    plugin: String,
    view: String,
    /// The document the view belongs to, given to the plugin with each
    /// request.
    document: Option<String>,
    id: SharedString,
    tree: Value,
    fields: HashMap<String, Field>,
    busy: bool,
    error: Option<SharedString>,
    /// The theme last sent to the plugin, as JSON text.
    theme: String,
    _theme: Option<Subscription>,
}

impl EventEmitter<PluginViewEvent> for PluginView {}

impl PluginView {
    /// A view a plugin returned, such as for a command, shown in a dialog.
    pub fn new(
        host: Host,
        plugin: impl Into<String>,
        view: impl Into<String>,
        tree: Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            host,
            plugin: plugin.into(),
            view: view.into(),
            document: None,
            id: "plugin-view".into(),
            tree,
            fields: HashMap::new(),
            busy: false,
            error: None,
            theme: super::view_theme(cx).to_string(),
            _theme: None,
        };
        this.follow_theme(cx);
        this.sync_fields(window, cx);
        this
    }

    /// A view of a document, or of a pane beside it, which the plugin
    /// returns for `view.open`; `id` names its element.
    pub fn open(
        host: Host,
        plugin: impl Into<String>,
        view: impl Into<String>,
        document: Option<String>,
        id: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            host,
            plugin: plugin.into(),
            view: view.into(),
            document,
            id: id.into(),
            tree: Value::Null,
            fields: HashMap::new(),
            busy: false,
            error: None,
            theme: super::view_theme(cx).to_string(),
            _theme: None,
        };
        this.follow_theme(cx);
        this.reopen(cx);
        this
    }

    /// Tells the plugin when the theme changes, with `view.theme`, and shows
    /// the view it returns (section 5.8).
    fn follow_theme(&mut self, cx: &mut Context<Self>) {
        self._theme = Some(cx.observe_global::<gpui_kit::component::Theme>(|this, cx| {
            let theme = super::view_theme(cx);
            let text = theme.to_string();
            if text == this.theme || this.tree.is_null() {
                return;
            }
            this.theme = text;
            let mut params = json!({ "view": this.view, "theme": theme });
            if let Some(document) = &this.document {
                params["document"] = document.clone().into();
            }
            let reply = this.host.request(
                &this.plugin,
                "view.theme",
                params,
                this.document.iter().cloned().collect(),
                cx,
            );
            cx.spawn(async move |this, cx| {
                // A plugin that does not answer keeps its view as it is.
                if let Ok(tree) = reply.await
                    && tree.is_object()
                {
                    this.update(cx, |this, cx| {
                        this.tree = tree;
                        cx.notify();
                    })
                    .ok();
                }
            })
            .detach();
            cx.notify();
        }));
    }

    pub fn plugin(&self) -> &str {
        &self.plugin
    }

    pub fn document(&self) -> Option<&str> {
        self.document.as_deref()
    }

    /// Shows the view for another document, as a pane does when another
    /// document becomes active.
    pub fn set_document(&mut self, document: Option<String>, cx: &mut Context<Self>) {
        if self.document != document {
            self.document = document;
            self.reopen(cx);
        }
    }

    /// Asks the plugin for the view again, as when its document changed.
    pub fn reopen(&mut self, cx: &mut Context<Self>) {
        let mut params = json!({ "view": self.view, "theme": super::view_theme(cx) });
        if let Some(document) = &self.document {
            params["document"] = document.clone().into();
        }
        let reply = self.host.request(
            &self.plugin,
            "view.open",
            params,
            self.document.iter().cloned().collect(),
            cx,
        );
        self.busy = true;
        cx.notify();
        let host = self.host.clone();
        cx.spawn(async move |this, cx| {
            let result = reply.await;
            let wrote = host.take_wrote();
            this.update(cx, |this, cx| {
                this.busy = false;
                if wrote {
                    cx.emit(PluginViewEvent::Wrote);
                }
                match result {
                    Ok(tree) => {
                        this.tree = tree;
                        this.error = None;
                    }
                    Err(error) => this.error = Some(error.message.into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub fn tree(&self) -> &Value {
        &self.tree
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn busy(&self) -> bool {
        self.busy
    }

    /// Creates the state of new input fields, and shows values the plugin
    /// changed in fields the user is not editing.
    fn sync_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut inputs = Vec::new();
        collect_inputs(&self.tree, &mut inputs);
        for (id, value, placeholder, secret, multiline) in inputs {
            match self.fields.get_mut(&id) {
                Some(field) => {
                    if field.sent != value && !field.state.focused(window, cx) {
                        field.state.set_value(value.clone(), window, cx);
                        field.sent = value;
                    }
                }
                None => {
                    let control = id.clone();
                    let on_blur =
                        move |this: &mut Self, event: &InputEvent, cx: &mut Context<Self>| {
                            if let InputEvent::Blur = event {
                                let events = this.changed_fields(Some(&control), cx);
                                this.send(events, cx);
                            }
                        };
                    let (state, subscription) = if multiline {
                        let state = cx.new(|cx| {
                            TextareaState::new(window, cx)
                                .placeholder(placeholder)
                                .default_value(value.clone())
                        });
                        let subscription =
                            cx.subscribe_in(&state, window, move |this, _, event, _, cx| {
                                on_blur(this, event, cx)
                            });
                        (FieldState::Area(state), subscription)
                    } else {
                        let state = cx.new(|cx| {
                            InputState::new(window, cx)
                                .placeholder(placeholder)
                                .masked(secret)
                                .default_value(value.clone())
                        });
                        let subscription =
                            cx.subscribe_in(&state, window, move |this, _, event, _, cx| {
                                on_blur(this, event, cx)
                            });
                        (FieldState::Line(state), subscription)
                    };
                    self.fields.insert(
                        id,
                        Field {
                            state,
                            sent: value,
                            _subscription: subscription,
                        },
                    );
                }
            }
        }
    }

    /// The events of fields whose text changed since it was sent: all of
    /// them, or only `only`.
    fn changed_fields(&mut self, only: Option<&str>, cx: &App) -> Vec<(String, Value)> {
        let mut events = Vec::new();
        for (id, field) in &mut self.fields {
            if only.is_some_and(|only| only != id) {
                continue;
            }
            let text = field.state.value(cx);
            if text != field.sent {
                field.sent = text.clone();
                events.push((id.clone(), Value::String(text)));
            }
        }
        events.sort_by(|a, b| a.0.cmp(&b.0));
        events
    }

    /// Sends events to the plugin in order, showing each view it returns.
    fn send(&mut self, events: Vec<(String, Value)>, cx: &mut Context<Self>) {
        if events.is_empty() {
            return;
        }
        self.busy = true;
        self.error = None;
        cx.notify();
        let host = self.host.clone();
        let (plugin, view, document) = (
            self.plugin.clone(),
            self.view.clone(),
            self.document.clone(),
        );
        cx.spawn(async move |this, cx| {
            for (control, value) in events {
                let theme = cx.update(|cx| super::view_theme(cx));
                let mut params = json!({
                    "view": view, "control": control, "value": value, "theme": theme,
                });
                if let Some(document) = &document {
                    params["document"] = document.clone().into();
                }
                let reply = cx.update(|cx| {
                    host.request(
                        &plugin,
                        "view.event",
                        params,
                        document.iter().cloned().collect(),
                        cx,
                    )
                });
                let result = reply.await;
                let wrote = host.take_wrote();
                let stop = this
                    .update(cx, |this, cx| {
                        if wrote {
                            cx.emit(PluginViewEvent::Wrote);
                        }
                        match result {
                            Ok(tree) if tree.is_object() => {
                                this.tree = tree;
                                false
                            }
                            Ok(_) => false,
                            Err(error) => {
                                this.error = Some(error.message.into());
                                true
                            }
                        }
                    })
                    .unwrap_or(true);
                if stop {
                    break;
                }
            }
            this.update(cx, |this, cx| {
                this.busy = false;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// A button was pressed: changed fields first, then the button.
    pub fn press(&mut self, control: &str, cx: &mut Context<Self>) {
        let mut events = self.changed_fields(None, cx);
        events.push((control.to_owned(), Value::Null));
        self.send(events, cx);
    }

    fn render_component(&self, component: &Value, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let text = |name: &str| localized(&component[name]);
        let id = component["id"].as_str().unwrap_or_default().to_owned();
        match component["type"].as_str().unwrap_or_default() {
            kind @ ("column" | "row") => {
                let children: Vec<AnyElement> = component["children"]
                    .as_array()
                    .map(|children| {
                        children
                            .iter()
                            .map(|child| self.render_component(child, cx))
                            .collect()
                    })
                    .unwrap_or_default();
                let gap = match component["spacing"].as_str() {
                    Some("small") => px(4.),
                    Some("large") => px(16.),
                    _ => px(8.),
                };
                if kind == "row" {
                    h_flex()
                        .gap(gap)
                        .flex_wrap()
                        .items_center()
                        .children(children)
                        .into_any_element()
                } else {
                    v_flex().gap(gap).children(children).into_any_element()
                }
            }
            "heading" => Label::new(text("text"))
                .text_lg()
                .font_weight(FontWeight::SEMIBOLD)
                .into_any_element(),
            "text" => {
                let label = Label::new(text("text")).text_sm();
                match component["emphasis"].as_str() {
                    Some("strong") => label.font_weight(FontWeight::SEMIBOLD),
                    Some("muted") => label.text_color(muted),
                    Some("warning") => label.text_color(cx.theme().warning),
                    Some("error") => label.text_color(cx.theme().danger),
                    _ => label,
                }
                .into_any_element()
            }
            "markdown" => {
                // A plugin's view opens only addresses of origins the plugin
                // was granted.
                let grants = self
                    .host
                    .installed()
                    .into_iter()
                    .find(|plugin| plugin.id == self.plugin)
                    .map(|plugin| plugin.grants)
                    .unwrap_or_default();
                crate::shared::links::guard_with(
                    TextView::markdown(
                        SharedString::from(format!("plugin-markdown-{}", text("text").len())),
                        text("text"),
                    ),
                    move |url| {
                        refmd_plugins::capability::Capability::network_for(url)
                            .is_some_and(|origin| grants.allows(&origin))
                    },
                )
                .into_any_element()
            }
            "image" => match sanitize_svg(component["svg"].as_str().unwrap_or_default()) {
                Ok(svg) => {
                    let (width, height) = svg_size(&svg);
                    div()
                        .id(SharedString::from(format!(
                            "plugin-image-{}",
                            text("label")
                        )))
                        .role(Role::Image)
                        .aria_label(SharedString::from(text("label")))
                        .child(
                            img(Arc::new(Image::from_bytes(
                                ImageFormat::Svg,
                                svg.into_bytes(),
                            )))
                            .w(px(width))
                            .h(px(height)),
                        )
                        .into_any_element()
                }
                Err(_) => Label::new(text("label")).text_sm().into_any_element(),
            },
            "button" => {
                let control = id.clone();
                let button = Button::new(control_id(&id))
                    .label(text("label"))
                    .disabled(self.busy)
                    .on_click(cx.listener(move |this, _, _, cx| this.press(&control, cx)));
                if component["primary"].as_bool() == Some(true) {
                    button.primary().into_any_element()
                } else {
                    button.into_any_element()
                }
            }
            "checkbox" => {
                let control = id.clone();
                Checkbox::new(control_id(&id))
                    .label(text("label"))
                    .checked(component["checked"].as_bool().unwrap_or(false))
                    .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                        this.send(vec![(control.clone(), Value::Bool(*checked))], cx)
                    }))
                    .into_any_element()
            }
            "input" => match self.fields.get(&id).map(|field| field.state.clone()) {
                Some(FieldState::Line(state)) => v_flex()
                    .gap_1()
                    .child(Label::new(text("label")).text_sm())
                    .child(
                        Input::new(&state)
                            .id(control_id(&id))
                            .aria_label(SharedString::from(text("label"))),
                    )
                    .into_any_element(),
                Some(FieldState::Area(state)) => v_flex()
                    .gap_1()
                    .child(Label::new(text("label")).text_sm())
                    .child(
                        Textarea::new(&state)
                            .accessibility_id(control_id(&id))
                            .h(px(120.))
                            .aria_label(SharedString::from(text("label"))),
                    )
                    .into_any_element(),
                None => div().into_any_element(),
            },
            "select" => {
                let current = component["value"].as_str().unwrap_or_default().to_owned();
                let options: Vec<(String, String)> = component["options"]
                    .as_array()
                    .map(|options| {
                        options
                            .iter()
                            .map(|option| {
                                (
                                    option["value"].as_str().unwrap_or_default().to_owned(),
                                    localized(&option["label"]),
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                v_flex()
                    .gap_1()
                    .child(Label::new(text("label")).text_sm())
                    .child(
                        h_flex()
                            .gap_1()
                            .flex_wrap()
                            .children(options.into_iter().enumerate().map(
                                |(index, (value, label))| {
                                    let control = id.clone();
                                    let chosen = value.clone();
                                    Button::new(SharedString::from(format!("plugin-{id}-{index}")))
                                        .small()
                                        .label(label)
                                        .selected(value == current)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.send(
                                                vec![(
                                                    control.clone(),
                                                    Value::String(chosen.clone()),
                                                )],
                                                cx,
                                            )
                                        }))
                                },
                            )),
                    )
                    .into_any_element()
            }
            "list" => v_flex()
                .gap_1()
                .children(
                    component["items"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|item| self.render_component(item, cx)),
                )
                .into_any_element(),
            "table" => {
                let columns: Vec<String> = component["columns"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(localized)
                    .collect();
                v_flex()
                    .gap_1()
                    .child(h_flex().gap_2().children(columns.into_iter().map(|column| {
                        div().flex_1().child(
                            Label::new(column)
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD),
                        )
                    })))
                    .children(
                        component["rows"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .map(|row| {
                                h_flex()
                                    .gap_2()
                                    .children(row.as_array().into_iter().flatten().map(|cell| {
                                        div().flex_1().child(self.render_component(cell, cx))
                                    }))
                            }),
                    )
                    .into_any_element()
            }
            "divider" => div()
                .h(px(1.))
                .w_full()
                .bg(cx.theme().border)
                .into_any_element(),
            // Unknown components are shown as nothing.
            _ => div().into_any_element(),
        }
    }
}

/// The input fields of a view: identifier, value, placeholder, whether the
/// value is secret, and whether it has several lines.
fn collect_inputs(component: &Value, out: &mut Vec<(String, String, String, bool, bool)>) {
    if component["type"] == "input"
        && let Some(id) = component["id"].as_str()
    {
        out.push((
            id.to_owned(),
            localized(&component["value"]),
            localized(&component["placeholder"]),
            component["secret"].as_bool().unwrap_or(false),
            component["multiline"].as_bool().unwrap_or(false),
        ));
    }
    for key in ["children", "items"] {
        for child in component[key].as_array().into_iter().flatten() {
            collect_inputs(child, out);
        }
    }
    for row in component["rows"].as_array().into_iter().flatten() {
        for cell in row.as_array().into_iter().flatten() {
            collect_inputs(cell, out);
        }
    }
}

impl Render for PluginView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_fields(window, cx);
        v_flex()
            .id(self.id.clone())
            .test_support()
            .w_full()
            .gap_3()
            .child(self.render_component(&self.tree.clone(), cx))
            .when_some(self.error.clone(), |this, error| {
                this.child(
                    div()
                        .id("plugin-error")
                        .role(Role::Alert)
                        .aria_label(error.clone())
                        .test_support()
                        .child(Label::new(error).text_sm().text_color(cx.theme().danger)),
                )
            })
    }
}
