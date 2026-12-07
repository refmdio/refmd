//! Plugin views (docs/plugins.md, section 5.8): trees of components that a
//! plugin returns as JSON, drawn with the client's own components, whose
//! controls send `view.event` and are replaced by the view the plugin
//! returns. A view shows in a dialog, in a pane beside the editor, or as a
//! document of a plugin-defined type; the last two belong to a document,
//! which their requests give the plugin.
//!
//! Boards show lanes of cards side by side. Draggable cards move by
//! dragging, or with the keyboard through their "Move to…" menu, which lists
//! the lanes and positions (requirement 2.5). Components may carry a
//! `variant`, drawn with the theme's colors for its meaning, and a `name`;
//! themes and the plugin's own stylesheet style them inside
//! `plugin-view[id]` by type, name, and variant (docs/themes.md, section
//! 10).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::label::Label;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{ActiveTheme as _, Selectable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use refmd_plugins::sanitize::sanitize_svg;
use serde_json::{Value, json};

use super::Host;
pub use super::localized;
use crate::shared::theme_parts::{PartName, PluginPart, Themed as _, plugin_style_of, refine};
use crate::shared::theme_style::{Stylesheet, Vocabulary};

thread_local! {
    /// The stylesheets of plugins, parsed once per plugin and text.
    static SHEETS: RefCell<HashMap<(String, String), Rc<Stylesheet>>> =
        RefCell::new(HashMap::new());
}

/// A plugin's stylesheet from its manifest, which may style only its own
/// views.
fn plugin_sheet(host: &Host, plugin: &str) -> Option<Rc<Stylesheet>> {
    let style = host
        .installed()
        .into_iter()
        .find(|installed| installed.id == plugin)?
        .manifest
        .style?;
    SHEETS.with(|sheets| {
        Some(
            sheets
                .borrow_mut()
                .entry((plugin.to_owned(), style.clone()))
                .or_insert_with(|| {
                    Rc::new(Stylesheet::parse_for_plugin(
                        &style,
                        &Vocabulary::version(1),
                        plugin,
                    ))
                })
                .clone(),
        )
    })
}

/// A component's `name`, if it is one: lowercase letters, digits, and
/// hyphens, at most 64 bytes.
fn part_name(component: &Value) -> Option<&str> {
    component["name"].as_str().filter(|name| {
        !name.is_empty()
            && name.len() <= 64
            && name
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    })
}

/// A component as a part of its plugin's view: named by `name`, its own or
/// its type's, with its variant.
fn part(component: &Value, name: &str) -> PluginPart {
    let attributes = component["variant"]
        .as_str()
        .map(|variant| vec![("variant".into(), SharedString::from(variant.to_owned()))])
        .unwrap_or_default();
    (SharedString::from(name.to_owned()), attributes)
}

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

/// The identifier of the first control of `tree` whose identifier starts
/// with `prefix`.
#[cfg(test)]
pub fn find_control(tree: Value, prefix: &str) -> Option<String> {
    if let Some(id) = tree["id"].as_str().filter(|id| id.starts_with(prefix)) {
        return Some(id.to_owned());
    }
    match tree {
        Value::Object(map) => map
            .into_iter()
            .find_map(|(_, value)| find_control(value, prefix)),
        Value::Array(items) => items
            .into_iter()
            .find_map(|value| find_control(value, prefix)),
        _ => None,
    }
}

/// The element identifier of a control.
pub fn control_id(control: &str) -> SharedString {
    format!("plugin-{control}").into()
}

pub enum PluginViewEvent {
    /// The plugin changed documents or data.
    Wrote,
    /// The plugin answered an event of the view, in which it may have
    /// opened a document or a view.
    Answered,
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
    /// For a view of the plugin's own, the workspace shown, given to the
    /// plugin with each request: it may use documents of its own types
    /// there.
    workspace: Option<String>,
    id: SharedString,
    tree: Value,
    fields: HashMap<String, Field>,
    busy: bool,
    /// Events waiting to be sent, and whether they are being sent: one at
    /// a time, so that the plugin receives them, and the view shows its
    /// answers, in the order they happened, as a field left by pressing a
    /// button beside it.
    queue: std::collections::VecDeque<(String, Value)>,
    sending: bool,
    error: Option<SharedString>,
    /// The theme last sent to the plugin, as JSON text.
    theme: String,
    _theme: Option<Subscription>,
    /// The focus of each card, so that cards are reached with the keyboard.
    cards: RefCell<HashMap<String, FocusHandle>>,
    /// The plugin's stylesheet, and the parts above the component being
    /// drawn.
    sheet: Option<Rc<Stylesheet>>,
    parts: RefCell<Vec<PluginPart>>,
    /// The Markdown parts this frame has drawn so far, by a hash of their
    /// text, which with how many of the same text came before keys each
    /// one's laid-out text: stable when parts are added before it, and
    /// never shared by two parts.
    markdowns: RefCell<HashMap<u64, usize>>,
}

/// A card being dragged on a board: the view and board it belongs to, and
/// how it is shown while it moves.
#[derive(Clone)]
struct DraggedCard {
    view: EntityId,
    board: String,
    card: String,
    title: SharedString,
}

impl Render for DraggedCard {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_3()
            .py_2()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().background)
            .shadow_md()
            .text_sm()
            .child(self.title.clone())
    }
}

/// The lanes of a board: identifier, title, and the identifiers of its
/// cards in order.
type Lanes = Vec<(String, String, Vec<String>)>;

/// Where a card lands when it moves before `before` in `lane`, or to the
/// end: the lane and the card's index there once it has left its place.
fn landing(lanes: &Lanes, card: &str, lane: &str, before: Option<&str>) -> Option<(String, usize)> {
    let (_, _, cards) = lanes.iter().find(|(id, _, _)| id == lane)?;
    let others: Vec<&String> = cards.iter().filter(|other| *other != card).collect();
    let index = before
        .and_then(|before| others.iter().position(|other| *other == before))
        .unwrap_or(others.len());
    Some((lane.to_owned(), index))
}

/// The places a card can move to with its "Move to…" menu: each position of
/// each lane but the one it holds, with its label.
fn destinations(lanes: &Lanes, card: &str) -> Vec<(String, usize, String)> {
    let mut out = Vec::new();
    for (lane, title, cards) in lanes {
        let here = cards.iter().position(|other| other == card);
        let count = cards.len() - usize::from(here.is_some());
        for index in 0..=count {
            if here == Some(index) {
                continue;
            }
            let label = crate::i18n::tr_with(
                "plugins.view_position",
                &[("lane", title), ("position", &(index + 1).to_string())],
            );
            out.push((lane.clone(), index, label.to_string()));
        }
    }
    out
}

/// The text a card is announced by: its first heading or text.
fn card_label(card: &Value) -> String {
    fn first_text(component: &Value) -> Option<String> {
        if matches!(component["type"].as_str(), Some("heading" | "text")) {
            let text = localized(&component["text"]);
            if !text.is_empty() {
                return Some(text);
            }
        }
        component["children"]
            .as_array()?
            .iter()
            .find_map(first_text)
    }
    first_text(card).unwrap_or_else(|| crate::i18n::tr("plugins.view_card").to_string())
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
            workspace: None,
            id: "plugin-view".into(),
            tree,
            fields: HashMap::new(),
            busy: false,
            queue: Default::default(),
            sending: false,
            error: None,
            theme: super::view_theme(cx).to_string(),
            _theme: None,
            cards: RefCell::default(),
            sheet: None,
            parts: RefCell::default(),
            markdowns: Default::default(),
        };
        this.sheet = plugin_sheet(&this.host, &this.plugin);
        this.follow_theme(cx);
        this.sync_fields(window, cx);
        this
    }

    /// A view of the plugin's own, not of a document, in a tab or the
    /// sidebar, given the workspace shown.
    pub fn open_own(
        host: Host,
        plugin: impl Into<String>,
        view: impl Into<String>,
        workspace: Option<String>,
        id: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self::open(host, plugin, view, None, id, cx);
        if workspace.is_some() {
            this.set_workspace(workspace, cx);
        }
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
            workspace: None,
            id: id.into(),
            tree: Value::Null,
            fields: HashMap::new(),
            busy: false,
            queue: Default::default(),
            sending: false,
            error: None,
            theme: super::view_theme(cx).to_string(),
            _theme: None,
            cards: RefCell::default(),
            sheet: None,
            parts: RefCell::default(),
            markdowns: Default::default(),
        };
        this.sheet = plugin_sheet(&this.host, &this.plugin);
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
            this.give(&mut params);
            let reply = this
                .host
                .request(&this.plugin, "view.theme", params, this.context(), cx);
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

    /// What each request gives the plugin: the view's document, and the
    /// workspace shown for a view of its own.
    fn give(&self, params: &mut Value) {
        if let Some(document) = &self.document {
            params["document"] = document.clone().into();
        }
        if let Some(workspace) = &self.workspace {
            params["workspace"] = workspace.clone().into();
        }
    }

    fn context(&self) -> Vec<String> {
        self.document
            .iter()
            .chain(self.workspace.iter())
            .cloned()
            .collect()
    }

    /// Shows a view of the plugin's own for another workspace, as when
    /// another is shown.
    pub fn set_workspace(&mut self, workspace: Option<String>, cx: &mut Context<Self>) {
        if self.workspace != workspace {
            self.workspace = workspace;
            self.reopen(cx);
        }
    }

    pub fn workspace(&self) -> Option<&str> {
        self.workspace.as_deref()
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
        self.give(&mut params);
        let reply = self
            .host
            .request(&self.plugin, "view.open", params, self.context(), cx);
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
    /// changed in fields the user is not editing, or has not changed since
    /// their text was sent, as a field a plugin empties after a button
    /// beside it used its text.
    fn sync_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut inputs = Vec::new();
        collect_inputs(&self.tree, &mut inputs);
        for (id, value, placeholder, secret, multiline) in inputs {
            match self.fields.get_mut(&id) {
                Some(field) => {
                    let untouched = field.state.value(cx) == field.sent;
                    if field.sent != value && (untouched || !field.state.focused(window, cx)) {
                        field.state.set_value(value.clone(), window, cx);
                        field.sent = value;
                    }
                }
                None => {
                    let control = id.clone();
                    let on_blur =
                        move |this: &mut Self, event: &InputEvent, cx: &mut Context<Self>| {
                            // Leaving the field, or Enter in a single-line one.
                            if let InputEvent::Blur | InputEvent::PressEnter { .. } = event {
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

    /// Sends events to the plugin in order, after those already waiting,
    /// showing each view it returns.
    fn send(&mut self, events: Vec<(String, Value)>, cx: &mut Context<Self>) {
        if events.is_empty() {
            return;
        }
        self.queue.extend(events);
        self.busy = true;
        self.error = None;
        cx.notify();
        if self.sending {
            return;
        }
        self.sending = true;
        let host = self.host.clone();
        let (plugin, view, document, workspace) = (
            self.plugin.clone(),
            self.view.clone(),
            self.document.clone(),
            self.workspace.clone(),
        );
        cx.spawn(async move |this, cx| {
            while let Some((control, value)) = this
                .update(cx, |this, _| this.queue.pop_front())
                .ok()
                .flatten()
            {
                let theme = cx.update(|cx| super::view_theme(cx));
                let mut params = json!({
                    "view": view, "control": control, "value": value, "theme": theme,
                });
                if let Some(document) = &document {
                    params["document"] = document.clone().into();
                }
                if let Some(workspace) = &workspace {
                    params["workspace"] = workspace.clone().into();
                }
                let context: Vec<String> =
                    document.iter().chain(workspace.iter()).cloned().collect();
                let reply =
                    cx.update(|cx| host.request(&plugin, "view.event", params, context, cx));
                let result = reply.await;
                let wrote = host.take_wrote();
                let stop = this
                    .update(cx, |this, cx| {
                        if wrote {
                            cx.emit(PluginViewEvent::Wrote);
                        }
                        // What the plugin opened shows now.
                        cx.emit(PluginViewEvent::Answered);
                        match result {
                            Ok(tree) if tree.is_object() => {
                                this.tree = tree;
                                false
                            }
                            Ok(_) => false,
                            Err(error) => {
                                // What was to follow is dropped with it.
                                this.error = Some(error.message.into());
                                this.queue.clear();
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
                this.sending = false;
                this.busy = false;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// A button was pressed: changed fields first, then the button.
    pub fn press(&mut self, control: &str, cx: &mut Context<Self>) {
        self.press_with(control, Value::Null, cx);
    }

    /// A control acted with a value, as a menu item chosen or a card moved:
    /// changed fields first, then the control.
    pub fn press_with(&mut self, control: &str, value: Value, cx: &mut Context<Self>) {
        let mut events = self.changed_fields(None, cx);
        events.push((control.to_owned(), value));
        self.send(events, cx);
    }

    /// Moves a card of a board, as dragging it or its "Move to…" menu does.
    pub fn move_card(
        &mut self,
        board: &str,
        card: &str,
        lane: &str,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        self.press_with(
            board,
            json!({ "move": card, "lane": lane, "index": index }),
            cx,
        );
    }

    fn card_focus(&self, card: &str, cx: &mut Context<Self>) -> FocusHandle {
        self.cards
            .borrow_mut()
            .entry(card.to_owned())
            .or_insert_with(|| cx.focus_handle())
            .clone()
    }

    /// Draws a component's `variant` with the theme's colors for its
    /// meaning (section 5.8).
    #[inline(never)]
    fn decorate(&self, component: &Value, element: AnyElement, cx: &App) -> AnyElement {
        let Some(variant) = component["variant"].as_str() else {
            return element;
        };
        let theme = cx.theme();
        let wrapper = div().child(element);
        match variant {
            "card" => wrapper
                .p_3()
                .rounded(theme.radius)
                .border_1()
                .border_color(theme.border)
                .bg(theme.background),
            "badge" => wrapper
                .self_start()
                .px_2()
                .rounded_full()
                .bg(theme.secondary)
                .text_color(theme.secondary_foreground)
                .text_xs(),
            "accent" => wrapper.text_color(theme.primary),
            "muted" => wrapper.text_color(theme.muted_foreground),
            "subtle" => wrapper.p_2().rounded(theme.radius).bg(theme.muted),
            "success" => wrapper.text_color(theme.success),
            "warning" => wrapper.text_color(theme.warning),
            "danger" => wrapper.text_color(theme.danger),
            _ => wrapper,
        }
        .into_any_element()
    }

    /// A card: activated by a click or Enter; on a board, draggable cards
    /// also move by dragging and with their "Move to…" menu.
    fn render_card(
        &self,
        card: &Value,
        board: Option<(&str, &Lanes)>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = card["id"].as_str().unwrap_or_default().to_owned();
        let focus = self.card_focus(&id, cx);
        let label = card_label(card);
        let theme = cx.theme().clone();
        let children: Vec<AnyElement> = card["children"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|child| self.render_component(child, cx))
            .collect();
        let activate = id.clone();
        let pressed = id.clone();
        let mut element = v_flex()
            .id(SharedString::from(format!("plugin-card-{id}")))
            .test_support()
            .track_focus(&focus)
            .role(Role::Button)
            .aria_label(SharedString::from(label.clone()))
            .gap_1()
            .p_3()
            .rounded(theme.radius)
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .cursor_pointer()
            .focus(|style| style.border_color(theme.ring))
            .on_click(cx.listener(move |this, _, _, cx| this.press(&activate, cx)))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                    this.press(&pressed, cx);
                    cx.stop_propagation();
                }
            }))
            .children(children);
        let draggable = card["draggable"].as_bool() == Some(true);
        if let (true, Some((board, lanes))) = (draggable, board) {
            let view = cx.entity_id();
            let dragged = DraggedCard {
                view,
                board: board.to_owned(),
                card: id.clone(),
                title: label.clone().into(),
            };
            // Dropped on another card, the dragged one goes before it.
            let lane = lanes
                .iter()
                .find(|(_, _, cards)| cards.contains(&id))
                .map(|(lane, _, _)| lane.clone())
                .unwrap_or_default();
            let (target, drop_lanes, drop_board) = (id.clone(), lanes.clone(), board.to_owned());
            let entity = cx.entity().downgrade();
            let moves = destinations(lanes, &id);
            let (moving, move_board) = (id.clone(), board.to_owned());
            element = element
                .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
                .drag_over::<DraggedCard>(move |style, dragged, _, cx| {
                    if dragged.view == view {
                        style.border_color(cx.theme().primary)
                    } else {
                        style
                    }
                })
                .on_drop(cx.listener(move |this, dragged: &DraggedCard, _, cx| {
                    if dragged.view != view || dragged.board != drop_board {
                        return;
                    }
                    if let Some((lane, index)) =
                        landing(&drop_lanes, &dragged.card, &lane, Some(&target))
                    {
                        this.move_card(&drop_board, &dragged.card, &lane, index, cx);
                    }
                    cx.stop_propagation();
                }))
                .child(
                    h_flex().justify_end().child(
                        Button::new(SharedString::from(format!("plugin-move-{id}")))
                            .ghost()
                            .small()
                            .label(crate::i18n::tr("plugins.view_move"))
                            .dropdown_menu(move |menu, _, _| {
                                moves.iter().fold(menu, |menu, (lane, index, label)| {
                                    let (entity, board, card, lane, index) = (
                                        entity.clone(),
                                        move_board.clone(),
                                        moving.clone(),
                                        lane.clone(),
                                        *index,
                                    );
                                    menu.item(PopupMenuItem::new(label.clone()).on_click(
                                        move |_, _, cx| {
                                            entity
                                                .update(cx, |this, cx| {
                                                    this.move_card(&board, &card, &lane, index, cx)
                                                })
                                                .ok();
                                        },
                                    ))
                                })
                            }),
                    ),
                );
        }
        element.into_any_element()
    }

    /// A board: its lanes side by side, scrolled horizontally, each a drop
    /// target for its own draggable cards.
    fn render_board(&self, component: &Value, cx: &mut Context<Self>) -> AnyElement {
        let board = component["id"].as_str().unwrap_or_default().to_owned();
        let lanes_json: Vec<Value> = component["lanes"].as_array().cloned().unwrap_or_default();
        let lanes: Lanes = lanes_json
            .iter()
            .map(|lane| {
                (
                    lane["id"].as_str().unwrap_or_default().to_owned(),
                    localized(&lane["title"]),
                    lane["cards"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|card| card["id"].as_str().map(str::to_owned))
                        .collect(),
                )
            })
            .collect();
        let view = cx.entity_id();
        let theme = cx.theme().clone();
        h_flex()
            .id(SharedString::from(format!("plugin-board-{board}")))
            .items_start()
            .gap_3()
            .overflow_x_scroll()
            .children(
                lanes_json
                    .iter()
                    .zip(&lanes)
                    .map(|(lane_json, (lane, title, _))| {
                        let cards: Vec<AnyElement> = lane_json["cards"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .map(|card| self.render_card(card, Some((&board, &lanes)), cx))
                            .collect();
                        let (drop_board, drop_lane, drop_lanes) =
                            (board.clone(), lane.clone(), lanes.clone());
                        v_flex()
                            .id(SharedString::from(format!("plugin-lane-{board}-{lane}")))
                            .test_support()
                            .role(Role::Group)
                            .aria_label(SharedString::from(title.clone()))
                            .w(px(240.))
                            .flex_none()
                            .gap_2()
                            .p_2()
                            .rounded(theme.radius)
                            .bg(theme.muted)
                            .child(
                                Label::new(title.clone())
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD),
                            )
                            .children(cards)
                            .drag_over::<DraggedCard>(move |style, dragged, _, cx| {
                                if dragged.view == view {
                                    style.bg(cx.theme().accent)
                                } else {
                                    style
                                }
                            })
                            // Dropped on a lane, not on a card, a card goes to its end.
                            .on_drop(cx.listener(move |this, dragged: &DraggedCard, _, cx| {
                                if dragged.view != view || dragged.board != drop_board {
                                    return;
                                }
                                if let Some((lane, index)) =
                                    landing(&drop_lanes, &dragged.card, &drop_lane, None)
                                {
                                    this.move_card(&drop_board, &dragged.card, &lane, index, cx);
                                }
                            }))
                    }),
            )
            .into_any_element()
    }

    /// The client's parts down to this view: `plugin-view[id]`.
    fn chain(&self) -> Vec<PartName> {
        vec![
            PartName::new("window"),
            PartName::new("plugin-view").attribute("id", self.plugin.clone()),
        ]
    }

    fn render_component(&self, component: &Value, cx: &mut Context<Self>) -> AnyElement {
        let kind = component["type"].as_str().unwrap_or_default();
        // Its children are inside it: the part of its name, or of its type.
        let own = part(component, part_name(component).unwrap_or(kind));
        self.parts.borrow_mut().push(own);
        let element = self.render_part(component, cx);
        self.parts.borrow_mut().pop();
        let element = self.decorate(component, element, cx);
        self.style_part(component, element, cx)
    }

    /// Applies the plugin's and the theme's rules for the component: those
    /// for its type, then those for its name, which win.
    #[inline(never)]
    fn style_part(&self, component: &Value, element: AnyElement, cx: &App) -> AnyElement {
        let kind = component["type"].as_str().unwrap_or_default();
        let chain = self.chain();
        let sheet = self.sheet.as_deref();
        let mut parts = self.parts.borrow().clone();
        parts.push(part(component, kind));
        let mut style = (*plugin_style_of(&chain, &parts, sheet, cx)).clone();
        if let Some(name) = part_name(component) {
            parts.pop();
            parts.push(part(component, name));
            style.overlay(&plugin_style_of(&chain, &parts, sheet, cx));
        }
        if style.is_empty() {
            return element;
        }
        let mut wrapper = div().child(element);
        refine(wrapper.style(), &style, cx);
        wrapper.into_any_element()
    }

    /// A component: its containers here, which nest others, and every
    /// other kind in [`Self::render_leaf`], so that each level of nesting
    /// takes only a small stack frame, as a browser's stack is small.
    fn render_part(&self, component: &Value, cx: &mut Context<Self>) -> AnyElement {
        match component["type"].as_str().unwrap_or_default() {
            "column" | "row" => self.render_layout(component, cx),
            "list" | "table" => self.render_collection(component, cx),
            _ => self.render_leaf(component, cx),
        }
    }

    #[inline(never)]
    fn render_layout(&self, component: &Value, cx: &mut Context<Self>) -> AnyElement {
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
            _ => div().into_any_element(),
        }
    }

    #[inline(never)]
    fn render_collection(&self, component: &Value, cx: &mut Context<Self>) -> AnyElement {
        match component["type"].as_str().unwrap_or_default() {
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
            _ => div().into_any_element(),
        }
    }

    #[inline(never)]
    fn render_leaf(&self, component: &Value, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let text = |name: &str| localized(&component[name]);
        let id = component["id"].as_str().unwrap_or_default().to_owned();
        // A field or choice may be named by its label without showing it,
        // as a search field by its placeholder; a box has a height of rows.
        let label_hidden = component["label_hidden"].as_bool() == Some(true);
        let rows = component["rows"].as_u64().unwrap_or(4).clamp(1, 20);
        match component["type"].as_str().unwrap_or_default() {
            "heading" => Label::new(text("text"))
                .text_lg()
                .font_weight(FontWeight::SEMIBOLD)
                .into_any_element(),
            // Its size comes from the view, so that a stylesheet can set it.
            "text" => {
                let label = Label::new(text("text"));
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
                let hash = {
                    use std::hash::{Hash as _, Hasher as _};
                    let mut hasher = std::collections::hash_map::DefaultHasher::new();
                    text("text").hash(&mut hasher);
                    hasher.finish()
                };
                let repeat = {
                    let mut seen = self.markdowns.borrow_mut();
                    let count = seen.entry(hash).or_default();
                    *count += 1;
                    *count - 1
                };
                crate::shared::links::guard_with(
                    crate::shared::late_fonts::markdown(
                        SharedString::from(format!("plugin-markdown-{hash:x}-{repeat}")),
                        text("text"),
                        cx,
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
                // Not disabled while earlier events are sent: they are sent
                // in order, and a press as a field loses focus, which sends
                // the field's text first, would otherwise be lost.
                let button = Button::new(control_id(&id))
                    .label(text("label"))
                    .on_click(cx.listener(move |this, _, _, cx| this.press(&control, cx)));
                let button = if component["primary"].as_bool() == Some(true) {
                    button.primary()
                } else {
                    button
                };
                // A button keeps the width of its label, also in a column,
                // which stretches what it holds.
                h_flex().child(button).into_any_element()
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
                    .when(!label_hidden, |this| {
                        this.child(Label::new(text("label")).text_sm())
                    })
                    .child(
                        Input::new(&state)
                            .id(control_id(&id))
                            .aria_label(SharedString::from(text("label"))),
                    )
                    .into_any_element(),
                Some(FieldState::Area(state)) => v_flex()
                    .gap_1()
                    .when(!label_hidden, |this| {
                        this.child(Label::new(text("label")).text_sm())
                    })
                    .child(
                        div().id(control_id(&id)).test_support().child(
                            Textarea::new(&state)
                                .accessibility_id(control_id(&id))
                                .h(rems(rows as f32 * 1.5 + 1.))
                                .aria_label(SharedString::from(text("label"))),
                        ),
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
                    .when(!label_hidden, |this| {
                        this.child(Label::new(text("label")).text_sm())
                    })
                    .child(
                        h_flex()
                            .id(SharedString::from(format!("plugin-{id}-options")))
                            .role(Role::Group)
                            .aria_label(SharedString::from(text("label")))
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
                                        .toggled(value == current)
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
            "divider" => div()
                .h(px(1.))
                .w_full()
                .bg(cx.theme().border)
                .into_any_element(),
            "menu" => {
                let items: Vec<(String, String)> = component["items"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|item| {
                        (
                            item["id"].as_str().unwrap_or_default().to_owned(),
                            localized(&item["label"]),
                        )
                    })
                    .collect();
                let entity = cx.entity().downgrade();
                // With `icon: "more"`, a small button of three dots named,
                // and told in its tooltip, by the label, as beside an item
                // of a list.
                let button = if component["icon"] == "more" {
                    let label = SharedString::from(text("label"));
                    Button::new(control_id(&id))
                        .ghost()
                        .small()
                        .icon(gpui_kit::component::IconName::Ellipsis)
                        .tooltip(label.clone())
                        .accessibility_label(label)
                } else {
                    Button::new(control_id(&id)).label(text("label"))
                };
                button
                    .dropdown_menu(move |menu, _, _| {
                        items.iter().fold(menu, |menu, (item, label)| {
                            let (entity, control, item) =
                                (entity.clone(), id.clone(), item.clone());
                            menu.item(PopupMenuItem::new(label.clone()).on_click(
                                move |_, _, cx| {
                                    entity
                                        .update(cx, |this, cx| {
                                            this.press_with(
                                                &control,
                                                Value::String(item.clone()),
                                                cx,
                                            )
                                        })
                                        .ok();
                                },
                            ))
                        })
                    })
                    .into_any_element()
            }
            "card" => self.render_card(component, None, cx),
            "board" => self.render_board(component, cx),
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
    for lane in component["lanes"].as_array().into_iter().flatten() {
        for card in lane["cards"].as_array().into_iter().flatten() {
            collect_inputs(card, out);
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
        self.markdowns.borrow_mut().clear();
        v_flex()
            .id(self.id.clone())
            .test_support()
            .w_full()
            .gap_3()
            .text_sm()
            .themed(&self.chain(), cx)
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

#[cfg(test)]
#[path = "view_tests.rs"]
mod tests;
