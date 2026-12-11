//! Plugin views (docs/plugins.md, section 5): a plugin answers with data and
//! a template's name; the client fills the template (`template.rs`), reads
//! the markup (`markup.rs`), styles it with the client's default
//! stylesheet, the plugin's stylesheet, `style` attributes, and the theme,
//! and draws it here with its own components. What the user does is sent as
//! `view.event`; the plugin answers with a whole view or with updates, and
//! what the user did with elements that keep their identifiers stays.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::Hasher as _;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::Button;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::label::Label;
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::text::{TextView, TextViewState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use refmd_plugins::sanitize::sanitize_svg;
use serde_json::{Value, json};

use super::Host;
pub use super::localized;
use super::markup::{self, Element, Node, Update};
use super::template::Templates;
use crate::shared::theme_parts::refine;
use crate::shared::theme_style::{Part, PartStyle, States, Stylesheet, Vocabulary};
use crate::shared::theme_values::{Display as CssDisplay, Length, ListStyle};

/// The width diagrams and images are drawn for.
pub const RENDER_WIDTH: u32 = 720;

/// The most elements a view draws; longer lists are `refmd-list`.
const MAX_ELEMENTS: usize = 50_000;

/// The client's default stylesheet for the elements of plugin views
/// (section 5.6), written with the theme's variables.
pub const DEFAULT_STYLESHEET: &str = include_str!("default.css");

/// The size of text in plugin views, before their stylesheets.
const BASE_FONT: f32 = 14.;

thread_local! {
    /// Stylesheets by plugin and text: the plugin's, the default for its
    /// views, and its elements' `style` attributes.
    static SHEETS: RefCell<HashMap<(String, u64), Rc<Stylesheet>>> = RefCell::new(HashMap::new());
    /// Templates by plugin and a hash of its templates and messages.
    static TEMPLATES: RefCell<HashMap<(String, u64), Rc<Templates>>> = RefCell::new(HashMap::new());
}

/// Clears cached plugin stylesheets and templates (on sign-out or account switch).
pub(crate) fn clear_caches() {
    SHEETS.with(|sheets| sheets.borrow_mut().clear());
    TEMPLATES.with(|templates| templates.borrow_mut().clear());
}

fn hash_of(text: &impl std::hash::Hash) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

/// A stylesheet of `plugin`'s views, parsed once per text.
fn sheet(plugin: &str, text: &str) -> Rc<Stylesheet> {
    SHEETS.with(|sheets| {
        sheets
            .borrow_mut()
            .entry((plugin.to_owned(), hash_of(&text)))
            .or_insert_with(|| {
                Rc::new(Stylesheet::parse_for_plugin(
                    text,
                    &Vocabulary::version(1),
                    plugin,
                ))
            })
            .clone()
    })
}

/// A plugin's templates, read once per text.
fn templates_of(host: &Host, plugin: &str) -> Rc<Templates> {
    let manifest = host
        .installed()
        .into_iter()
        .find(|installed| installed.id == plugin)
        .map(|installed| installed.manifest);
    let (sources, messages) = manifest
        .map(|manifest| (manifest.templates, manifest.messages))
        .unwrap_or_default();
    let key = (plugin.to_owned(), hash_of(&(&sources, &messages)));
    TEMPLATES.with(|cache| {
        cache
            .borrow_mut()
            .entry(key)
            .or_insert_with(|| Rc::new(Templates::new(&sources, &messages)))
            .clone()
    })
}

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

pub enum PluginViewEvent {
    /// The plugin changed documents or data.
    Wrote,
    /// The plugin answered an event of the view, in which it may have
    /// opened a document or a view.
    Answered,
    /// The user clicked an attach button (`data-action="attach"`) inside the
    /// plugin view; the host should pick a file, encrypt/attach it to this
    /// document, and call [`PluginView::deliver_attachment`].
    AttachRequest { target: String },
}

/// The state of a field: one line, or several.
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

    fn focus(&self, window: &mut Window, cx: &mut App) {
        match self {
            Self::Line(state) => state.update(cx, |state, cx| state.focus(window, cx)),
            Self::Area(state) => state.update(cx, |state, cx| state.focus(window, cx)),
        }
    }
}

struct Field {
    state: FieldState,
    /// The value last sent to the plugin or received from it.
    sent: String,
    /// The value the markup gave last.
    given: String,
    _subscriptions: Vec<Subscription>,
}

/// An element being dragged: the view, the element, and its kind.
#[derive(Clone)]
struct Dragged {
    view: EntityId,
    id: String,
    kind: String,
    label: SharedString,
}

impl Render for Dragged {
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
            .child(self.label.clone())
    }
}

/// A part of the chain an element's style is computed for.
#[derive(Clone)]
struct Step {
    tag: String,
    attributes: Vec<(String, String)>,
    states: States,
}

/// What an element is drawn within.
#[derive(Clone)]
struct Within {
    steps: Vec<Step>,
    /// The font size, in pixels, which `em` lengths are relative to.
    font: f32,
    /// Text keeps its line breaks and spaces, as in `pre`.
    pre: bool,
}

pub struct PluginView {
    host: Host,
    plugin: String,
    view: String,
    /// The name of the view instance, for the plugin (section 2.7).
    instance: String,
    /// Where the view is shown (section 5.1).
    place: &'static str,
    /// The document the view belongs to, given to the plugin with each
    /// request.
    document: Option<String>,
    /// For a view of the plugin's own, the workspace shown, given to the
    /// plugin with each request.
    workspace: Option<String>,
    /// The attachment shown, for an attachment viewer (section 6.19).
    attachment: Option<String>,
    /// Optional URL fragment (e.g. `page=2&height=400`) from an inline embed.
    fragment: Option<String>,
    /// The signed-in user's label and whether the document can be edited.
    author: Option<String>,
    editable: bool,
    /// Whether the user is currently dragging files over this view to attach.
    file_drop_active: bool,
    /// The element the view is drawn as.
    id: SharedString,
    templates: Rc<Templates>,
    markup: Vec<Node>,
    /// The data of the last whole view, which `refmd-list` draws its items
    /// from.
    data: Value,
    /// A tab's title and the pane header's buttons, from the answer.
    title: Option<String>,
    actions: Vec<(String, String, Value)>,
    fields: HashMap<String, Field>,
    /// The states the client keeps by identifier: checkboxes, open
    /// `details`, focus and scrolling.
    checked: HashMap<String, bool>,
    open: HashMap<String, bool>,
    focus: RefCell<HashMap<String, FocusHandle>>,
    scrolls: RefCell<HashMap<String, ScrollHandle>>,
    lists: RefCell<HashMap<String, ListState>>,
    /// The element to focus or scroll to once drawn.
    wanted_focus: Option<String>,
    wanted_scroll: Option<String>,
    /// The bounds of the children of drop targets, by target, as last drawn.
    drop_children: Rc<RefCell<HashMap<String, Vec<Bounds<Pixels>>>>>,
    drop_bounds: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    busy: bool,
    /// Events waiting to be sent, and whether they are being sent: one at
    /// a time, in the order they happened.
    queue: VecDeque<Value>,
    sending: bool,
    error: Option<SharedString>,
    /// What the client left out or could not draw, for the plugin's report.
    pub report: Vec<String>,
    /// The theme last sent to the plugin, as JSON text.
    theme: String,
    _theme: Option<Subscription>,
    /// The view's size as last drawn, which `@media` and `vw` and `vh`
    /// are measured against.
    size: Rc<Cell<(f32, f32)>>,
    /// Timers and clocks are drawn, and the view draws itself each second.
    ticking: Option<Task<()>>,
    /// Text views of `refmd-markdown` elements, by element, with the
    /// source their marks were highlighted on.
    #[allow(clippy::type_complexity)]
    markdowns: RefCell<HashMap<String, (String, Entity<TextViewState>, Option<String>, u64)>>,
    /// Drawing surfaces (`refmd-canvas`), by element id.
    canvases: RefCell<HashMap<String, (Entity<super::canvas::PluginCanvas>, Subscription)>>,
    /// The field that has the focus in this frame, which matches `:focus`,
    /// and its containers `:focus-within`.
    focused_field: Option<String>,
    /// The scrolling of a view that fills its place.
    scroll: ScrollHandle,
    /// Throttled `view.text` updates for previews and selection-following
    /// status bar items (sections 6.12 and 6.13).
    pending_text: Option<(Option<String>, (usize, usize))>,
    sending_text: bool,
    last_text_sent: Option<i64>,
    last_text: Option<String>,
    last_selection: Option<(usize, usize)>,
}

impl EventEmitter<PluginViewEvent> for PluginView {}

static NEXT_INSTANCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

impl PluginView {
    fn blank(
        host: Host,
        plugin: String,
        view: String,
        place: &'static str,
        document: Option<String>,
        id: SharedString,
        cx: &mut Context<Self>,
    ) -> Self {
        let templates = templates_of(&host, &plugin);
        let mut report: Vec<String> = templates
            .errors
            .iter()
            .map(|(name, error)| format!("the template {name} could not be read: {error}"))
            .collect();
        report.dedup();
        let instance = format!(
            "{}",
            NEXT_INSTANCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        if let Some(calls) = host.client_calls() {
            calls.set_view(&instance, Some(&plugin));
        }
        // The plugin forgets the instance once it is gone.
        cx.on_release({
            let (host, plugin, instance) = (host.clone(), plugin.clone(), instance.clone());
            move |_, cx| {
                if let Some(calls) = host.client_calls() {
                    calls.set_view(&instance, None);
                }
                drop(host.request(
                    &plugin,
                    "view.close",
                    json!({ "instance": instance }),
                    Vec::new(),
                    cx,
                ));
            }
        })
        .detach();
        Self {
            host,
            plugin,
            view,
            instance,
            place,
            document,
            workspace: None,
            attachment: None,
            fragment: None,
            author: None,
            editable: true,
            file_drop_active: false,
            id,
            templates,
            markup: Vec::new(),
            data: Value::Null,
            title: None,
            actions: Vec::new(),
            fields: HashMap::new(),
            checked: HashMap::new(),
            open: HashMap::new(),
            focus: RefCell::default(),
            scrolls: RefCell::default(),
            lists: RefCell::default(),
            wanted_focus: None,
            wanted_scroll: None,
            drop_children: Rc::default(),
            drop_bounds: Rc::default(),
            busy: false,
            queue: VecDeque::new(),
            sending: false,
            error: None,
            report,
            theme: super::view_theme(cx).to_string(),
            _theme: None,
            size: Rc::new(Cell::new((RENDER_WIDTH as f32, 600.))),
            ticking: None,
            markdowns: RefCell::default(),
            canvases: RefCell::default(),
            focused_field: None,
            scroll: ScrollHandle::new(),
            pending_text: None,
            sending_text: false,
            last_text_sent: None,
            last_text: None,
            last_selection: None,
        }
    }

    /// A view a plugin returned, such as for a command, shown in a dialog.
    pub fn new(
        host: Host,
        plugin: impl Into<String>,
        view: impl Into<String>,
        answer: Value,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self::blank(
            host,
            plugin.into(),
            view.into(),
            "dialog",
            None,
            "plugin-view".into(),
            cx,
        );
        this.follow_theme(cx);
        this.answer(answer, cx);
        this
    }

    /// A view of the plugin's own, not of a document, in a tab or a sidebar,
    /// given the workspace shown.
    pub fn open_own(
        host: Host,
        plugin: impl Into<String>,
        view: impl Into<String>,
        place: &'static str,
        workspace: Option<String>,
        id: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self::blank(host, plugin.into(), view.into(), place, None, id.into(), cx);
        this.workspace = workspace;
        this.follow_theme(cx);
        this.reopen(cx);
        this
    }

    /// A view of a document, or of a pane beside it, which the plugin
    /// returns for `view.open`; `id` names its element.
    pub fn open(
        host: Host,
        plugin: impl Into<String>,
        view: impl Into<String>,
        place: &'static str,
        document: Option<String>,
        id: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self::blank(
            host,
            plugin.into(),
            view.into(),
            place,
            document,
            id.into(),
            cx,
        );
        this.follow_theme(cx);
        this.reopen(cx);
        this
    }

    /// A view of a document of a plugin-defined type, with the current
    /// user's label (`author`) and whether the user may edit it (`editable`).
    #[allow(clippy::too_many_arguments)]
    pub fn open_document(
        host: Host,
        plugin: impl Into<String>,
        view: impl Into<String>,
        document: String,
        author: Option<String>,
        editable: bool,
        id: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self::blank(
            host,
            plugin.into(),
            view.into(),
            "document",
            Some(document),
            id.into(),
            cx,
        );
        this.author = author.filter(|a| !a.trim().is_empty());
        this.editable = editable;
        this.follow_theme(cx);
        this.reopen(cx);
        this
    }

    /// Updates the signed-in user's display name once loaded from the backend.
    pub fn set_author(&mut self, author: Option<String>) {
        self.author = author.filter(|a| !a.trim().is_empty());
    }

    /// Delivers a host-created E2EE attachment Markdown link (e.g. from the
    /// file picker or drag-and-drop) back to the plugin view as an `"attached"`
    /// event on `target`.
    pub fn deliver_attachment(&mut self, target: &str, link: String, cx: &mut Context<Self>) {
        self.event(target, "attached", Value::String(link), cx);
    }

    /// Highlights editable text areas in this plugin view while files are
    /// dragged over the window/pane.
    pub fn set_file_drop_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.file_drop_active != active {
            self.file_drop_active = active;
            cx.notify();
        }
    }

    /// An attachment viewer tab (section 6.19), given both the document and
    /// the attachment so `attachment.get` works without `documents:read`.
    pub fn open_attachment(
        host: Host,
        plugin: impl Into<String>,
        view: impl Into<String>,
        document: String,
        attachment: String,
        id: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::open_attachment_with_fragment(host, plugin, view, document, attachment, None, id, cx)
    }

    /// An attachment viewer with an optional URL fragment (such as
    /// `page=2&height=400`) forwarded in `view.open` parameters.
    #[allow(clippy::too_many_arguments)]
    pub fn open_attachment_with_fragment(
        host: Host,
        plugin: impl Into<String>,
        view: impl Into<String>,
        document: String,
        attachment: String,
        fragment: Option<String>,
        id: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self::blank(
            host,
            plugin.into(),
            view.into(),
            "attachment",
            Some(document),
            id.into(),
            cx,
        );
        this.attachment = Some(attachment);
        this.fragment = fragment.filter(|f| !f.trim().is_empty());
        this.follow_theme(cx);
        this.reopen(cx);
        this
    }

    /// Tells the plugin when the theme changes, with `view.theme`, and shows
    /// the view it returns (section 5.12).
    fn follow_theme(&mut self, cx: &mut Context<Self>) {
        self._theme = Some(cx.observe_global::<gpui_kit::component::Theme>(|this, cx| {
            let theme = super::view_theme(cx);
            let text = theme.to_string();
            if text == this.theme || this.markup.is_empty() {
                return;
            }
            this.theme = text;
            let mut params =
                json!({ "instance": this.instance, "view": this.view, "theme": theme });
            this.give(&mut params);
            let reply = this
                .host
                .request(&this.plugin, "view.theme", params, this.context(), cx);
            cx.spawn(async move |this, cx| {
                if let Ok(answer) = reply.await {
                    this.update(cx, |this, cx| this.answer(answer, cx)).ok();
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

    pub fn instance(&self) -> &str {
        &self.instance
    }

    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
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
        if let Some(attachment) = &self.attachment {
            params["attachment"] = attachment.clone().into();
        }
        if let Some(fragment) = &self.fragment {
            params["fragment"] = fragment.clone().into();
        }
        if let Some(author) = &self.author {
            params["author"] = author.clone().into();
        }
        params["editable"] = self.editable.into();
    }

    fn context(&self) -> Vec<String> {
        self.document
            .iter()
            .chain(self.workspace.iter())
            .chain(self.attachment.iter())
            .cloned()
            .collect()
    }

    /// Shows a view of the plugin's own for another workspace.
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
        let mut params = json!({
            "instance": self.instance,
            "view": self.view,
            "place": self.place,
            "theme": super::view_theme(cx),
            "language": crate::i18n::current().tag(),
        });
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
                    Ok(answer) => {
                        this.error = None;
                        this.answer(answer, cx);
                    }
                    Err(error) => this.error = Some(error.message.into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The markup the view shows.
    pub fn markup(&self) -> &[Node] {
        &self.markup
    }

    /// The text of the markup, for tests.
    pub fn text(&self) -> String {
        Element {
            tag: "div".into(),
            attributes: Vec::new(),
            children: self.markup.clone(),
        }
        .text()
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn busy(&self) -> bool {
        self.busy
    }

    /// Fills `template` with `data`, and reads the markup.
    fn fill(&mut self, template: &str, data: &Value, cx: &App) -> Option<Vec<Node>> {
        let theme = super::view_theme(cx);
        match self
            .templates
            .fill(template, data, crate::i18n::current().tag(), &theme)
        {
            Ok(html) => {
                let mut report = Vec::new();
                let nodes = markup::parse(&html, &mut report);
                self.note(report);
                Some(nodes)
            }
            Err(error) => {
                self.note([format!("the template {template} failed: {error}")]);
                self.error = Some(crate::i18n::tr_with(
                    "plugins.view_failed",
                    &[("plugin", &self.plugin)],
                ));
                None
            }
        }
    }

    fn note(&mut self, lines: impl IntoIterator<Item = String>) {
        for line in lines {
            if !self.report.contains(&line) && self.report.len() < 200 {
                self.report.push(line);
            }
        }
    }

    /// Applies updates pushed by `view.update` (section 5.9).
    pub fn apply_updates(&mut self, updates: Value, cx: &mut Context<Self>) {
        self.answer(json!({ "updates": updates }), cx);
    }

    /// Sends `view.text` with the active document's text and selection, at
    /// most every 50 ms and only the latest while busy (sections 6.12, 6.13).
    pub fn send_text(&mut self, text: &str, selection: (usize, usize), cx: &mut Context<Self>) {
        let text_changed = self.last_text.as_deref() != Some(text);
        let selection_changed = self.last_selection != Some(selection);
        if !text_changed && !selection_changed {
            return;
        }
        let next_text = if text_changed {
            self.last_text = Some(text.to_owned());
            Some(text.to_owned())
        } else {
            None
        };
        self.last_selection = Some(selection);
        self.pending_text = match self.pending_text.take() {
            Some((Some(prev), _)) if next_text.is_none() => Some((Some(prev), selection)),
            _ => Some((next_text, selection)),
        };
        if self.sending_text {
            return;
        }
        self.sending_text = true;
        let delay = self.last_text_sent.and_then(|last| {
            let elapsed = Duration::from_millis((now_millis() - last).max(0) as u64);
            Duration::from_millis(50).checked_sub(elapsed)
        });
        cx.spawn(async move |this, cx| {
            if let Some(delay) = delay {
                cx.background_executor().timer(delay).await;
            }
            loop {
                let request = this
                    .update(cx, |this, cx| {
                        let Some((text, (start, end))) = this.pending_text.take() else {
                            this.sending_text = false;
                            return None;
                        };
                        this.last_text_sent = Some(now_millis());
                        let mut params = json!({
                            "instance": this.instance,
                            "view": this.view,
                            "selection": { "start": start, "end": end },
                        });
                        if let Some(text) = text {
                            params["text"] = text.into();
                        }
                        this.give(&mut params);
                        let reply = this.host.request(
                            &this.plugin,
                            "view.text",
                            params,
                            this.context(),
                            cx,
                        );
                        Some((this.host.clone(), reply))
                    })
                    .ok()
                    .flatten();
                let Some((host, reply)) = request else {
                    return;
                };
                let result = reply.await;
                let wrote = host.take_wrote();
                let keep_going = this
                    .update(cx, |this, cx| {
                        if wrote {
                            cx.emit(PluginViewEvent::Wrote);
                        }
                        if let Ok(answer) = result {
                            this.answer(answer, cx);
                        }
                        let more = this.pending_text.is_some();
                        if !more {
                            this.sending_text = false;
                        }
                        more
                    })
                    .unwrap_or(false);
                if !keep_going {
                    return;
                }
            }
        })
        .detach();
    }

    /// Shows a view answer (section 5.1): a whole view, or updates.
    pub fn answer(&mut self, answer: Value, cx: &mut Context<Self>) {
        if let Some(template) = answer["template"].as_str() {
            let data = answer["data"].clone();
            if let Some(nodes) = self.fill(template, &data, cx) {
                if markup::count(&nodes) > MAX_ELEMENTS {
                    self.note(["the view has more than 50,000 elements".to_owned()]);
                    self.error = Some(crate::i18n::tr_with(
                        "plugins.view_failed",
                        &[("plugin", &self.plugin)],
                    ));
                } else {
                    self.markup = nodes;
                    self.data = data;
                    self.error = None;
                }
            }
            self.title = answer["title"].as_str().map(str::to_owned);
            self.actions = answer["actions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|action| {
                    Some((
                        action["id"].as_str()?.to_owned(),
                        localized(&action["title"]),
                        action["icon"].clone(),
                    ))
                })
                .collect();
        }
        if let Some(updates) = answer["updates"].as_array() {
            for update in updates.clone() {
                self.update_with(&update, cx);
            }
        }
        cx.notify();
    }

    /// Applies one update (section 5.9).
    fn update_with(&mut self, update: &Value, cx: &mut Context<Self>) {
        let target = update["target"].as_str().unwrap_or_default().to_owned();
        let action = update["action"].as_str().unwrap_or_default();
        // Items of a long list change in its data.
        if let Some(list) = markup::element_by_id(&self.markup, &target)
            .filter(|element| element.tag == "refmd-list")
            .cloned()
        {
            self.update_list(&list, action, update);
            return;
        }
        let markup = |this: &mut Self| -> Option<Vec<Node>> {
            let template = update["template"].as_str()?;
            this.fill(template, &update["data"], cx)
        };
        let update = match action {
            "replace" => markup(self).map(|nodes| Update::Replace(target.clone(), nodes)),
            "update" => markup(self).map(|nodes| Update::Content(target.clone(), nodes)),
            "append" => markup(self).map(|nodes| Update::Append(target.clone(), nodes)),
            "prepend" => markup(self).map(|nodes| Update::Prepend(target.clone(), nodes)),
            "before" => markup(self).map(|nodes| Update::Before(target.clone(), nodes)),
            "after" => markup(self).map(|nodes| Update::After(target.clone(), nodes)),
            "remove" => Some(Update::Remove(target.clone())),
            "attributes" => Some(Update::Attributes(
                target.clone(),
                update["attributes"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(name, value)| (name.clone(), value.as_str().map(str::to_owned)))
                    .collect(),
            )),
            "scroll" => {
                self.wanted_scroll = Some(target.clone());
                None
            }
            "focus" => {
                self.wanted_focus = Some(target.clone());
                None
            }
            other => {
                self.note([format!("left out an update of unknown action {other:?}")]);
                None
            }
        };
        if let Some(update) = update
            && !markup::apply(&mut self.markup, update)
        {
            self.note([format!(
                "left out an update whose target {target:?} is missing"
            )]);
        }
    }

    /// Adds, replaces, or removes items of a `refmd-list` in the data.
    fn update_list(&mut self, list: &Element, action: &str, update: &Value) {
        let Some(path) = list.attribute("items") else {
            return;
        };
        let key = list.attribute("key").unwrap_or("id").to_owned();
        let Some(items) = self
            .data
            .pointer_mut(&format!("/{}", path.replace('.', "/")))
        else {
            return;
        };
        let Some(items) = items.as_array_mut() else {
            return;
        };
        let added: Vec<Value> = match &update["data"] {
            Value::Array(added) => added.clone(),
            Value::Null => Vec::new(),
            one => vec![one.clone()],
        };
        let wanted = update["key"].clone();
        match action {
            "append" => items.extend(added),
            "prepend" => {
                items.splice(0..0, added);
            }
            "replace" => {
                if let Some(index) = items.iter().position(|item| item[&key] == wanted)
                    && let Some(new) = added.into_iter().next()
                {
                    items[index] = new;
                }
            }
            "remove" => items.retain(|item| item[&key] != wanted),
            _ => {}
        }
        if let Some(id) = list.id()
            && let Some(state) = self.lists.borrow().get(id)
        {
            state.reset(items.len());
        }
    }

    /// Makes the state of new fields, and shows values the plugin changed in
    /// fields the user is not editing, or has not changed since their value
    /// was sent; drops the fields that are gone.
    fn sync_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut found = Vec::new();
        collect_fields(&self.markup, &mut found);
        let ids: HashSet<String> = found.iter().map(|(id, ..)| id.clone()).collect();
        self.fields.retain(|id, _| ids.contains(id));
        for (id, value, placeholder, secret, multiline) in found {
            match self.fields.get_mut(&id) {
                // A field takes the plugin's value unless the user has
                // changed it since it was last sent (section 5.4).
                Some(field) => {
                    let current = field.state.value(cx);
                    if current == field.sent && current != value {
                        field.state.set_value(value.clone(), window, cx);
                        field.sent = value.clone();
                    }
                    field.given = value;
                }
                None => {
                    let field_id = id.clone();
                    let changed =
                        move |this: &mut Self, event: &InputEvent, cx: &mut Context<Self>| {
                            match event {
                                // Leaving the field, or Enter in a single-line input.
                                // In a multi-line textarea (e.g. journal composer),
                                // Enter and Shift+Enter insert newlines; submission
                                // happens only via the form's button or `data-keys`.
                                InputEvent::Blur => {
                                    this.field_changed(&field_id, cx);
                                }
                                InputEvent::PressEnter { shift, .. } => {
                                    this.field_changed(&field_id, cx);
                                    if !multiline && !*shift {
                                        this.submit_of(&field_id, cx);
                                    }
                                }
                                InputEvent::Change => this.field_typed(&field_id, cx),
                                _ => {}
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
                                changed(this, event, cx)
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
                                changed(this, event, cx)
                            });
                        (FieldState::Line(state), subscription)
                    };
                    self.fields.insert(
                        id,
                        Field {
                            state,
                            sent: value.clone(),
                            given: value,
                            _subscriptions: vec![subscription],
                        },
                    );
                }
            }
        }
        // What an update asked to focus.
        if let Some(target) = self.wanted_focus.take() {
            if let Some(field) = self.fields.get(&target) {
                field.state.clone().focus(window, cx);
            } else if let Some(handle) = self.focus.borrow().get(&target) {
                window.focus(handle, cx);
            }
        }
    }

    /// The values of fields that changed since they were sent, marked as
    /// sent.
    fn changed_fields(&mut self, cx: &App) -> serde_json::Map<String, Value> {
        let mut changed = serde_json::Map::new();
        for (id, field) in &mut self.fields {
            let value = field.state.value(cx);
            if value != field.sent {
                field.sent = value.clone();
                changed.insert(id.clone(), value.into());
            }
        }
        changed
    }

    /// A field's value changed and the field was left: `change`.
    fn field_changed(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(field) = self.fields.get(id) else {
            return;
        };
        let value = field.state.value(cx);
        if value != field.sent {
            self.event(id, "change", value.into(), cx);
        }
    }

    /// A field's text changed as it was typed: `input`, for fields that ask.
    fn field_typed(&mut self, id: &str, cx: &mut Context<Self>) {
        let asks = markup::element_by_id(&self.markup, id)
            .is_some_and(|element| element.words("data-events").any(|word| word == "input"));
        if asks && let Some(field) = self.fields.get(id) {
            let value = field.state.value(cx);
            // At most one waiting: the latest text replaces it.
            self.queue
                .retain(|event| !(event["target"] == id && event["type"] == "input"));
            self.event(id, "input", value.into(), cx);
        }
    }

    /// Enter in a single-line field of a form: `submit` of the form.
    fn submit_of(&mut self, field: &str, cx: &mut Context<Self>) {
        if let Some(form) = form_of(&self.markup, field) {
            self.event(&form, "submit", Value::Null, cx);
        }
    }

    /// Sends an event (section 5.4), with the fields changed since they
    /// were sent, after those already waiting.
    pub fn event(&mut self, target: &str, kind: &str, value: Value, cx: &mut Context<Self>) {
        let fields = self.changed_fields(cx);
        self.queue.push_back(json!({
            "target": target, "type": kind, "value": value, "fields": fields,
            "modifiers": [],
        }));
        self.busy = true;
        self.error = None;
        cx.notify();
        self.send(cx);
    }

    /// A button or another element was activated: `click`.
    pub fn press(&mut self, target: &str, cx: &mut Context<Self>) {
        self.event(target, "click", Value::Null, cx);
    }

    fn send(&mut self, cx: &mut Context<Self>) {
        if self.sending {
            return;
        }
        self.sending = true;
        let host = self.host.clone();
        let (plugin, view, instance, document, workspace) = (
            self.plugin.clone(),
            self.view.clone(),
            self.instance.clone(),
            self.document.clone(),
            self.workspace.clone(),
        );
        cx.spawn(async move |this, cx| {
            while let Some(event) = this
                .update(cx, |this, _| this.queue.pop_front())
                .ok()
                .flatten()
            {
                let mut params = json!({ "instance": instance, "view": view, "event": event });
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
                        cx.emit(PluginViewEvent::Answered);
                        match result {
                            Ok(answer) => {
                                this.answer(answer, cx);
                                false
                            }
                            Err(error) => {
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

    /// The style of the last step of `steps`, from the default stylesheet,
    /// the plugin's, the element's `style` attribute, and the theme, with
    /// lengths relative to the font size and the view resolved.
    fn style_of(&self, steps: &[Step], font: f32, cx: &App) -> PartStyle {
        let own = [("id", self.plugin.as_str())];
        let attributes: Vec<Vec<(&str, &str)>> = steps
            .iter()
            .map(|step| {
                step.attributes
                    .iter()
                    .map(|(name, value)| (name.as_str(), value.as_str()))
                    .collect()
            })
            .collect();
        let mut chain = vec![
            Part::new("window"),
            Part::new("plugin-view").attributes(&own),
        ];
        for (step, attributes) in steps.iter().zip(&attributes) {
            chain.push(
                Part::new(&step.tag)
                    .states(step.states)
                    .attributes(attributes),
            );
        }
        let dark = cx.theme().mode.is_dark();
        let width = Some(self.size.get().0);
        let variables = crate::shared::appearance::Appearance::variables(cx);
        let mut style =
            sheet(&self.plugin, DEFAULT_STYLESHEET).style_at(&chain, dark, width, &variables);
        if let Some(text) = self.plugin_style(cx) {
            style.overlay(&sheet(&self.plugin, &text).style_at(&chain, dark, width, &variables));
        }
        if let Some(last) = steps.last()
            && let Some((_, inline)) = last.attributes.iter().find(|(name, _)| name == "style")
        {
            let text = format!("{} {{ {inline} }}", last.tag);
            style.overlay(&sheet(&self.plugin, &text).style_at(&chain, dark, width, &variables));
        }
        if let Some(theme) =
            crate::shared::appearance::Appearance::stylesheet(cx).filter(|sheet| !sheet.is_empty())
        {
            style.overlay(&theme.style_at(&chain, dark, width, &variables));
        }
        resolve(&mut style, font, self.size.get());
        style
    }

    fn plugin_style(&self, _: &App) -> Option<String> {
        self.host
            .installed()
            .into_iter()
            .find(|installed| installed.id == self.plugin)?
            .manifest
            .style
    }

    fn focus_handle(&self, id: &str, cx: &mut Context<Self>) -> FocusHandle {
        self.focus
            .borrow_mut()
            .entry(id.to_owned())
            .or_insert_with(|| cx.focus_handle())
            .clone()
    }

    fn scroll_handle(&self, id: &str) -> ScrollHandle {
        self.scrolls
            .borrow_mut()
            .entry(id.to_owned())
            .or_default()
            .clone()
    }

    /// The step of an element within `within`, with its structural states.
    fn step(&self, element: &Element, first: bool, last: bool, cx: &App) -> Step {
        let mut states = States::NONE
            .with_if(States::FIRST_CHILD, first)
            .with_if(States::LAST_CHILD, last)
            .with_if(States::EMPTY, element.children.is_empty())
            .with_if(States::DISABLED, element.has("disabled"));
        if let Some(focused) = &self.focused_field {
            states = states
                .with_if(States::FOCUS, element.id() == Some(focused.as_str()))
                .with_if(
                    States::FOCUS_WITHIN,
                    element.id() == Some(focused.as_str()) || holds(element, focused),
                );
        }
        if let Some(id) = element.id() {
            let checked = self
                .checked
                .get(id)
                .copied()
                .unwrap_or_else(|| element.has("checked"));
            states = states.with_if(States::CHECKED, checked);
            let _ = cx;
        }
        Step {
            tag: element.tag.clone(),
            attributes: element.attributes.clone(),
            states,
        }
    }

    /// Draws `nodes` as the content of a box: blocks one under the other,
    /// and runs of text and inline elements as lines.
    fn flow(&self, nodes: &[Node], within: &Within, cx: &mut Context<Self>) -> Vec<AnyElement> {
        self.flow_as(nodes, within, false, cx)
    }

    /// Draws `nodes` as the content of a box; in a flex container, each
    /// element is an item of its own, as CSS lays them out.
    fn flow_as(
        &self,
        nodes: &[Node],
        within: &Within,
        items: bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        if items {
            let count = nodes
                .iter()
                .filter(|node| matches!(node, Node::Element(_)))
                .count();
            let mut position: usize = 0;
            let mut out = Vec::new();
            for node in nodes {
                match node {
                    // A menu shows from the button that opens it.
                    Node::Element(element) if element.tag == "refmd-menu" => {}
                    Node::Element(element) => {
                        out.push(self.element(
                            element,
                            within,
                            position == 0,
                            position.saturating_add(1) == count,
                            cx,
                        ));
                        position += 1;
                    }
                    Node::Text(text) => {
                        let text = if within.pre {
                            text.clone()
                        } else {
                            collapse(text)
                        };
                        if !text.trim().is_empty() {
                            out.push(
                                div()
                                    .child(SharedString::from(text.trim().to_owned()))
                                    .into_any_element(),
                            );
                        }
                    }
                }
            }
            return out;
        }
        let mut out = Vec::new();
        let mut run: Vec<(usize, &Node)> = Vec::new();
        let count = nodes
            .iter()
            .filter(|node| matches!(node, Node::Element(_)))
            .count();
        let mut element_index = 0;
        let mut positions = Vec::new();
        for node in nodes {
            if let Node::Element(_) = node {
                positions.push(element_index);
                element_index += 1;
            } else {
                positions.push(usize::MAX);
            }
        }
        for (node, position) in nodes.iter().zip(positions) {
            if matches!(node, Node::Element(element) if element.tag == "refmd-menu") {
                continue;
            }
            let block = match node {
                Node::Element(element) => {
                    let step = self.step(
                        element,
                        position == 0,
                        position.saturating_add(1) == count,
                        cx,
                    );
                    let mut steps = within.steps.clone();
                    steps.push(step);
                    let style = self.style_of(&steps, within.font, cx);
                    style.display.is_some() && is_block(element, &style)
                        || is_block_tag(&element.tag) && style.display != Some(CssDisplay::None)
                }
                Node::Text(_) => false,
            };
            if block {
                if !run.is_empty() {
                    out.extend(self.line(&run, within, count, cx));
                    run.clear();
                }
                if let Node::Element(element) = node {
                    out.push(self.element(
                        element,
                        within,
                        position == 0,
                        position.saturating_add(1) == count,
                        cx,
                    ));
                }
            } else {
                run.push((position, node));
            }
        }
        if !run.is_empty() {
            out.extend(self.line(&run, within, count, cx));
        }
        out
    }

    /// Draws a run of text and inline elements: as one text with styled
    /// spans where its elements are only styled text, or else as a row
    /// that wraps.
    fn line(
        &self,
        run: &[(usize, &Node)],
        within: &Within,
        count: usize,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let textual = run.iter().all(|(_, node)| match node {
            Node::Text(_) => true,
            Node::Element(element) => self.is_styled_text(element, within, cx),
        });
        if textual {
            let mut text = String::new();
            let mut spans = Vec::new();
            let mut clicks = Vec::new();
            for (position, node) in run {
                self.collect_spans(
                    node,
                    within,
                    *position == 0,
                    position.saturating_add(1) == count,
                    &mut text,
                    &mut spans,
                    &mut clicks,
                    cx,
                );
            }
            let text = if within.pre { text } else { collapse(&text) };
            let text = if within.pre {
                text
            } else {
                text.trim().to_owned()
            };
            if text.is_empty() {
                return None;
            }
            // Spans were measured before collapsing; map them by content.
            let spans = remap(&spans, &text);
            let styled = StyledText::new(SharedString::from(text.clone())).with_highlights(spans);
            if clicks.is_empty() {
                return Some(styled.into_any_element());
            }
            let ranges: Vec<std::ops::Range<usize>> = clicks
                .iter()
                .filter_map(|(range, _)| find_range(&text, range))
                .collect();
            let targets: Vec<String> = clicks.iter().map(|(_, target)| target.clone()).collect();
            let view = cx.entity().downgrade();
            return Some(
                InteractiveText::new(
                    SharedString::from(format!("{}-text-{}", self.id, hash_of(&text))),
                    styled,
                )
                .on_click(ranges, move |index, window, cx| {
                    let Some(target) = targets.get(index).cloned() else {
                        return;
                    };
                    view.update(cx, |this, cx| this.activate_link(&target, window, cx))
                        .ok();
                })
                .into_any_element(),
            );
        }
        let pieces: Vec<AnyElement> = run
            .iter()
            .filter_map(|(position, node)| match node {
                Node::Text(text) => {
                    let text = if within.pre {
                        text.clone()
                    } else {
                        collapse(text)
                    };
                    (!text.trim().is_empty())
                        .then(|| div().child(SharedString::from(text)).into_any_element())
                }
                Node::Element(element) => Some(self.element(
                    element,
                    within,
                    *position == 0,
                    position.saturating_add(1) == count,
                    cx,
                )),
            })
            .collect();
        (!pieces.is_empty()).then(|| {
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap_x(px(4.))
                .children(pieces)
                .into_any_element()
        })
    }

    /// Whether an element is only styled text: an inline element of text,
    /// without boxes of its own.
    fn is_styled_text(&self, element: &Element, within: &Within, cx: &App) -> bool {
        if !matches!(
            element.tag.as_str(),
            "span"
                | "strong"
                | "b"
                | "em"
                | "i"
                | "u"
                | "s"
                | "code"
                | "small"
                | "mark"
                | "a"
                | "label"
                | "time"
                | "br"
        ) {
            return false;
        }
        let mut steps = within.steps.clone();
        steps.push(self.step(element, false, false, cx));
        let style = self.style_of(&steps, within.font, cx);
        let boxed = style.padding.iter().any(Option::is_some)
            || style.border_width.iter().any(Option::is_some)
            || style.border_radius.is_some()
            || style.width.is_some()
            || style.height.is_some()
            || matches!(
                style.display,
                Some(CssDisplay::Block | CssDisplay::Flex | CssDisplay::Grid)
            )
            || element.has("data-drag")
            || element.has("data-context")
            || element.has("data-hover");
        !boxed
            && element.children.iter().all(|child| match child {
                Node::Text(_) => true,
                Node::Element(child) => {
                    let mut inner = within.clone();
                    inner.steps = steps.clone();
                    self.is_styled_text(child, &inner, cx)
                }
            })
    }

    /// Adds the text of `node` to `text`, with a span for each styled
    /// element and a click range for each link or clickable element.
    #[allow(clippy::too_many_arguments)]
    fn collect_spans(
        &self,
        node: &Node,
        within: &Within,
        first: bool,
        last: bool,
        text: &mut String,
        spans: &mut Vec<(std::ops::Range<usize>, HighlightStyle, String)>,
        clicks: &mut Vec<(String, String)>,
        cx: &App,
    ) {
        match node {
            Node::Text(own) => text.push_str(own),
            Node::Element(element) if element.tag == "br" => text.push('\n'),
            Node::Element(element) => {
                let mut steps = within.steps.clone();
                steps.push(self.step(element, first, last, cx));
                let style = self.style_of(&steps, within.font, cx);
                let start = text.len();
                let inner = Within {
                    steps,
                    font: style.font_size.unwrap_or(within.font),
                    pre: within.pre,
                };
                let count = element.children.len();
                for (index, child) in element.children.iter().enumerate() {
                    self.collect_spans(
                        child,
                        &inner,
                        index == 0,
                        index + 1 == count,
                        text,
                        spans,
                        clicks,
                        cx,
                    );
                }
                let content = text[start..].to_owned();
                spans.push((start..text.len(), highlight(&style), content.clone()));
                let clickable =
                    element.tag == "a" || element.words("data-events").any(|word| word == "click");
                if clickable {
                    let target = match element.attribute("href") {
                        Some(href) => format!("href:{href}"),
                        None => element.id().unwrap_or_default().to_owned(),
                    };
                    if !target.is_empty() {
                        clicks.push((content, target));
                    }
                }
            }
        }
    }

    /// A link or a clickable span was clicked.
    fn activate_link(&mut self, target: &str, window: &mut Window, cx: &mut Context<Self>) {
        match target.strip_prefix("href:") {
            Some(href) => self.follow(href, window, cx),
            None => self.press(target, cx),
        }
    }

    /// Follows a link's address (section 5.8): a document, or an address of
    /// an origin the plugin was granted, after the user confirms it.
    fn follow(&mut self, href: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(document) = href.strip_prefix("refmd:")
            && let Some((workspace, item)) = super::parse_document_id(document)
        {
            crate::shared::links::activate(
                &crate::shared::links::document_link(workspace, item),
                window,
                cx,
            );
            return;
        }
        let granted: Vec<String> = self
            .host
            .installed()
            .into_iter()
            .find(|installed| installed.id == self.plugin)
            .map(|installed| {
                installed
                    .grants
                    .0
                    .iter()
                    .filter_map(|grant| match grant {
                        refmd_plugins::capability::Capability::Network(origin) => {
                            Some(origin.clone())
                        }
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        crate::shared::links::activate_with(
            href,
            move |url| {
                granted
                    .iter()
                    .any(|origin| url.starts_with(&format!("{origin}/")) || url == origin)
            },
            window,
            cx,
        );
    }

    /// Draws an element.
    fn element(
        &self,
        element: &Element,
        within: &Within,
        first: bool,
        last: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let step = self.step(element, first, last, cx);
        let mut steps = within.steps.clone();
        steps.push(step.clone());
        let style = self.style_of(&steps, within.font, cx);
        if style.display == Some(CssDisplay::None) || element.has("hidden") {
            return div().into_any_element();
        }
        let font = style
            .font_size
            .or(style.font_size_em.map(|em| em * within.font))
            .unwrap_or(within.font);
        let inner = Within {
            steps: steps.clone(),
            font,
            pre: within.pre || element.tag == "pre",
        };
        let mut refinement = StyleRefinement::default();
        let mut resolved = style.clone();
        if resolved.font_size.is_none() && resolved.font_size_em.is_some() {
            resolved.font_size = Some(font);
        }
        refine(&mut refinement, &resolved, cx);
        let hover = self.state_refinement(&steps, States::HOVER, &style, within.font, cx);
        let active = self.state_refinement(&steps, States::ACTIVE, &style, within.font, cx);
        let id = element.id().map(str::to_owned);
        let element_id: ElementId = match &id {
            Some(id) => ElementId::Name(format!("plugin-{id}").into()),
            None => ElementId::Name(
                format!(
                    "{}:{}",
                    self.id,
                    hash_of(&(
                        &steps.len(),
                        &element.tag,
                        element.text().len(),
                        first,
                        last
                    ))
                )
                .into(),
            ),
        };
        match element.tag.as_str() {
            "button" => self.button(element, element_id, refinement, hover, active, &inner, cx),
            "input" => self.input(element, refinement, cx),
            "textarea" => self.textarea(element, refinement, cx),
            "select" => self.select(element, element_id, refinement, cx),
            "img" => self.image(element, refinement),
            "svg" => self.inline_svg(element, refinement),
            "refmd-icon" => {
                let name = element.attribute("name").unwrap_or_default();
                let icon = super::icon::PluginIcon::parse(&Value::String(name.to_owned())).icon();
                let mut wrapper = div().flex().items_center().child(icon);
                wrapper.style().refine(&refinement);
                let label = element.attribute("label").map(str::to_owned);
                wrapper
                    .id(element_id)
                    .when_some(label, |this, label| {
                        this.role(Role::Image).aria_label(label)
                    })
                    .into_any_element()
            }
            "refmd-markdown" => self.markdown(element, element_id, refinement, &inner, cx),
            "refmd-list" => self.list(element, element_id, refinement, &inner, cx),
            "refmd-timer" | "refmd-clock" => self.clock(element, refinement),
            "refmd-menu" => div().into_any_element(),
            "refmd-editor" => self.textarea(element, refinement, cx),
            "refmd-canvas" => self.canvas(element, element_id, refinement, cx),
            "details" => self.details(element, element_id, refinement, &inner, cx),
            "hr" => {
                let mut rule = div().w_full();
                rule.style().refine(&refinement);
                rule.into_any_element()
            }
            _ => self.boxed(
                element, element_id, refinement, hover, active, &inner, &style, cx,
            ),
        }
    }

    /// The refinement of an element in a state (`:hover`, `:active`), if
    /// the rules give it more than without.
    fn state_refinement(
        &self,
        steps: &[Step],
        state: States,
        base: &PartStyle,
        font: f32,
        cx: &App,
    ) -> Option<StyleRefinement> {
        let mut with = steps.to_vec();
        if let Some(last) = with.last_mut() {
            last.states = last.states.with(state);
        }
        let style = self.style_of(&with, font, cx);
        (style != *base).then(|| {
            let mut refinement = StyleRefinement::default();
            refine(&mut refinement, &style, cx);
            refinement
        })
    }

    /// A box: a container element, with its events, dragging, dropping,
    /// context menu, and list marker.
    #[allow(clippy::too_many_arguments)]
    fn boxed(
        &self,
        element: &Element,
        element_id: ElementId,
        refinement: StyleRefinement,
        hover: Option<StyleRefinement>,
        active: Option<StyleRefinement>,
        inner: &Within,
        style: &PartStyle,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = element.id().map(str::to_owned);
        let flex = matches!(style.display, Some(CssDisplay::Flex | CssDisplay::Grid));
        let mut children = self.flow_as(&element.children, inner, flex, cx);
        // A list item's marker.
        if element.tag == "li" {
            let marker = inner.steps.iter().rev().nth(1).map(|parent| {
                let parent_style =
                    self.style_of(&inner.steps[..inner.steps.len() - 1], inner.font, cx);
                (parent.tag.clone(), parent_style.list_style)
            });
            match marker {
                Some((_, Some(ListStyle::Disc))) => children.insert(
                    0,
                    div().flex_none().w(px(14.)).child("•").into_any_element(),
                ),
                Some((_, Some(ListStyle::Decimal))) => {
                    let number = element_position(element, &self.markup).map_or(1, |n| n + 1);
                    children.insert(
                        0,
                        div()
                            .flex_none()
                            .min_w(px(18.))
                            .child(format!("{number}."))
                            .into_any_element(),
                    )
                }
                _ => {}
            }
        }
        // The children of a drop target are measured, so that a drop lands
        // among them.
        let mut base = div();
        if let (Some(target), true) = (&id, element.has("data-drop")) {
            let children_bounds = self.drop_children.clone();
            let measured = target.clone();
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
        let events: Vec<String> = element.words("data-events").map(str::to_owned).collect();
        // Its content is inside it, before what measures it.
        container = container.children(children);
        if let Some(id) = &id {
            // Scrolling, kept by identifier.
            if matches!(
                style.overflow_y,
                Some(crate::shared::theme_values::Overflow::Scroll)
            ) {
                let handle = self.scroll_handle(id);
                container = container.overflow_y_scroll().track_scroll(&handle);
            }
            let clickable = events.iter().any(|event| event == "click") || element.tag == "summary";
            if clickable {
                let focus = self.focus_handle(id, cx);
                let target = id.clone();
                let keyed = id.clone();
                container = container
                    .track_focus(&focus)
                    .when(element.attribute("role").is_none(), |this| {
                        this.role(Role::Button)
                    })
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| this.press(&target, cx)))
                    .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                            this.press(&keyed, cx);
                            cx.stop_propagation();
                        }
                    }));
            }
            if events.iter().any(|event| event == "dblclick") {
                let target = id.clone();
                container =
                    container.on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                        if event.click_count() == 2 {
                            this.event(&target, "dblclick", Value::Null, cx);
                        }
                    }));
            }
            // Keys the element asks for, with focus on it or inside it.
            let keys: Vec<String> = element.words("data-keys").map(str::to_owned).collect();
            if !keys.is_empty() {
                let focus = self.focus_handle(id, cx);
                let target = id.clone();
                container = container.track_focus(&focus).on_key_down(cx.listener(
                    move |this, event: &KeyDownEvent, _, cx| {
                        let pressed = key_name(&event.keystroke);
                        if keys.iter().any(|key| key.eq_ignore_ascii_case(&pressed)) {
                            this.event(&target, "key", pressed.into(), cx);
                            cx.stop_propagation();
                        }
                    },
                ));
            }
            // Dragging, and its alternative from the keyboard.
            if element.attribute("draggable") == Some("true")
                && let Some(kind) = element.attribute("data-drag")
            {
                let dragged = Dragged {
                    view: cx.entity_id(),
                    id: id.clone(),
                    kind: kind.to_owned(),
                    label: element
                        .text()
                        .trim()
                        .chars()
                        .take(60)
                        .collect::<String>()
                        .into(),
                };
                container =
                    container.on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()));
                let destinations = self.destinations(kind, id);
                if !destinations.is_empty() {
                    let view = cx.entity().downgrade();
                    let moved = id.clone();
                    let container = container.context_menu(move |mut menu, _, _| {
                        for (target, index, label) in destinations.clone() {
                            let view = view.clone();
                            let moved = moved.clone();
                            menu =
                                menu.item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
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
                        menu
                    });
                    return container.into_any_element();
                }
            }
            // Dropping.
            if let Some(kinds) = element.attribute("data-drop") {
                let kinds: Vec<String> =
                    kinds.split_ascii_whitespace().map(str::to_owned).collect();
                let free = kinds.iter().any(|kind| kind == "free");
                let target = id.clone();
                let view_id = cx.entity_id();
                let children_bounds = self.drop_children.clone();
                let target_bounds = self.drop_bounds.clone();
                let measured_target = id.clone();
                let target_bounds_in = self.drop_bounds.clone();
                container = container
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
                        this.event(&target, "drop", value, cx);
                    }));
            }
            // A context menu of its own.
            if element.has("data-context")
                && let Some(menu) = element.children.iter().find_map(|child| match child {
                    Node::Element(menu) if menu.tag == "refmd-menu" => Some(menu.clone()),
                    _ => None,
                })
            {
                let view = cx.entity().downgrade();
                let items = menu_items(&menu);
                return container
                    .context_menu(move |popup, _, _| fill_menu(popup, &items, &view))
                    .into_any_element();
            }
            if events.iter().any(|event| event == "visible") {
                let target = id.clone();
                let view = cx.entity().downgrade();
                container = container.child(
                    canvas(
                        |_, _, _| {},
                        move |_, _, _, cx| {
                            let target = target.clone();
                            view.update(cx, |this, cx| this.became_visible(&target, cx))
                                .ok();
                        },
                    )
                    .size(px(0.)),
                );
            }
        }
        container.into_any_element()
    }

    /// `visible`, once for each element until the view changes.
    fn became_visible(&mut self, target: &str, cx: &mut Context<Self>) {
        let key = format!("visible:{target}");
        if self.open.insert(key, true).is_none() {
            let target = target.to_owned();
            cx.spawn(async move |this, cx| {
                this.update(cx, |this, cx| {
                    this.event(&target, "visible", Value::Null, cx)
                })
                .ok();
            })
            .detach();
        }
    }

    /// Where an element of `kind` can be moved: each drop target that takes
    /// it, at each position among its children.
    fn destinations(&self, kind: &str, dragged: &str) -> Vec<(String, usize, String)> {
        let mut targets = Vec::new();
        collect_targets(&self.markup, kind, &mut targets);
        let mut out = Vec::new();
        for (id, label, children) in targets {
            let others: Vec<&String> = children.iter().filter(|child| *child != dragged).collect();
            for index in 0..=others.len() {
                let position = crate::i18n::tr_with(
                    "plugins.move_to",
                    &[("lane", &label), ("position", &(index + 1).to_string())],
                );
                out.push((id.clone(), index, position.to_string()));
            }
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn button(
        &self,
        element: &Element,
        element_id: ElementId,
        refinement: StyleRefinement,
        hover: Option<StyleRefinement>,
        active: Option<StyleRefinement>,
        inner: &Within,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = element.id().unwrap_or_default().to_owned();
        let children = self.flow_as(&element.children, inner, true, cx);
        let label = element
            .attribute("aria-label")
            .or(element.attribute("title"))
            .map(str::to_owned)
            .unwrap_or_else(|| element.text().trim().to_owned());
        let disabled = element.has("disabled");
        // A button that opens a menu is the client's menu button.
        if let Some(menu) = element
            .attribute("popovertarget")
            .and_then(|target| markup::element_by_id(&self.markup, target))
            .filter(|menu| menu.tag == "refmd-menu")
        {
            let items = menu_items(menu);
            let view = cx.entity().downgrade();
            let mut button = Button::new(element_id)
                .children(children)
                .disabled(disabled)
                .accessibility_label(SharedString::from(label));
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
            .when(!disabled, |this| this.cursor_pointer())
            .children(children);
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
            .then(|| form_of(&self.markup, &id))
            .flatten();
        // A submit button submits its form, as Enter in its fields does.
        let is_attach = element.attribute("data-action") == Some("attach");
        let pressed = id.clone();
        let activate = move |this: &mut Self, cx: &mut Context<Self>| {
            if is_attach {
                cx.emit(PluginViewEvent::AttachRequest {
                    target: pressed.clone(),
                });
                return;
            }
            match &form {
                Some(form) => this.event(form, "submit", Value::String(pressed.clone()), cx),
                None => this.press(&pressed, cx),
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

    fn input(
        &self,
        element: &Element,
        refinement: StyleRefinement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(id) = element.id().map(str::to_owned) else {
            return div().into_any_element();
        };
        let kind = element.attribute("type").unwrap_or("text");
        let label = accessible_name(element, &self.markup);
        if matches!(kind, "checkbox" | "radio") {
            let checked = self
                .checked
                .get(&id)
                .copied()
                .unwrap_or_else(|| element.has("checked"));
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
                        for other in radio_group(&this.markup, group) {
                            this.checked.insert(other, false);
                        }
                    }
                    this.checked.insert(target.clone(), value);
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

    fn textarea(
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
        let label = accessible_name(element, &self.markup);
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

    fn select(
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
        let current = element
            .attribute("value")
            .map(str::to_owned)
            .or_else(|| {
                element.children.iter().find_map(|child| match child {
                    Node::Element(option) if option.has("selected") => {
                        option.attribute("value").map(str::to_owned)
                    }
                    _ => None,
                })
            })
            .unwrap_or_else(|| {
                options
                    .first()
                    .map(|(value, _)| value.clone())
                    .unwrap_or_default()
            });
        let shown = options
            .iter()
            .find(|(value, _)| *value == current)
            .map(|(_, label)| label.clone())
            .unwrap_or_default();
        let view = cx.entity().downgrade();
        let mut button = Button::new(element_id)
            .label(SharedString::from(shown))
            .accessibility_label(SharedString::from(accessible_name(element, &self.markup)));
        button.style().refine(&refinement);
        button
            .dropdown_menu(move |mut menu, _, _| {
                for (value, label) in options.clone() {
                    let view = view.clone();
                    let target = id.clone();
                    let checked = value == current;
                    menu = menu.item(PopupMenuItem::new(label).checked(checked).on_click(
                        move |_, _, cx| {
                            view.update(cx, |this, cx| {
                                this.event(&target, "change", value.clone().into(), cx)
                            })
                            .ok();
                        },
                    ));
                }
                menu
            })
            .into_any_element()
    }

    fn canvas(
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
            .map(super::canvas::parse_shapes)
            .unwrap_or_default();
        let tools = super::canvas::parse_tools(element.attribute("tools"));
        let target = element.id().map(str::to_owned);
        let entity = {
            let mut canvases = self.canvases.borrow_mut();
            if let Some((existing, _)) = canvases.get(&key) {
                let existing = existing.clone();
                drop(canvases);
                existing.update(cx, |canvas, cx| canvas.sync(shapes, tools, cx));
                existing
            } else {
                let entity = cx.new(|cx| super::canvas::PluginCanvas::new(shapes, tools, cx));
                let sub = cx.subscribe(&entity, move |this, _, event, cx| {
                    let super::canvas::CanvasEvent::Shapes {
                        added,
                        changed,
                        removed,
                    } = event;
                    if let Some(target) = &target {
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
                });
                canvases.insert(key, (entity.clone(), sub));
                entity
            }
        };
        let mut wrapper = div().id(element_id).w_full().child(entity);
        wrapper.style().refine(&refinement);
        wrapper.into_any_element()
    }

    fn details(
        &self,
        element: &Element,
        element_id: ElementId,
        refinement: StyleRefinement,
        inner: &Within,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = element
            .id()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{element_id:?}"));
        let open = self
            .open
            .get(&key)
            .copied()
            .unwrap_or_else(|| element.has("open"));
        let summary = element.children.iter().find_map(|child| match child {
            Node::Element(summary) if summary.tag == "summary" => Some(summary.clone()),
            _ => None,
        });
        let rest: Vec<Node> = element
            .children
            .iter()
            .filter(|child| !matches!(child, Node::Element(summary) if summary.tag == "summary"))
            .cloned()
            .collect();
        let toggled = key.clone();
        let tells =
            element.words("data-events").any(|word| word == "toggle") && element.id().is_some();
        let summary_label = summary
            .as_ref()
            .map(|summary| summary.text().trim().to_owned())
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
                    .children(
                        summary
                            .map(|summary| self.flow(&summary.children, inner, cx))
                            .unwrap_or_default(),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let now = !this.open.get(&toggled).copied().unwrap_or(open);
                        this.open.insert(toggled.clone(), now);
                        if tells {
                            this.event(&toggled, "toggle", now.into(), cx);
                        }
                        cx.notify();
                    })),
            )
            .when(open, |this| this.children(self.flow(&rest, inner, cx)))
            .into_any_element()
    }

    fn image(&self, element: &Element, refinement: StyleRefinement) -> AnyElement {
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
            .id(SharedString::from(format!(
                "{}:img:{}",
                self.id,
                hash_of(&source)
            )))
            .role(Role::Image)
            .aria_label(SharedString::from(alt))
            .into_any_element()
    }

    fn inline_svg(&self, element: &Element, refinement: StyleRefinement) -> AnyElement {
        let markup = element.attribute("markup").unwrap_or_default();
        let Ok(clean) = sanitize_svg(markup) else {
            return div().into_any_element();
        };
        let (width, height) = svg_size(&clean);
        let image = Arc::new(gpui_kit::Image::from_bytes(
            gpui_kit::ImageFormat::Svg,
            clean.into_bytes(),
        ));
        let mut drawn = div()
            .w(px(width))
            .h(px(height))
            .child(img(image).size_full());
        drawn.style().refine(&refinement);
        let label = element.attribute("aria-label").map(str::to_owned);
        drawn
            .id(SharedString::from(format!(
                "{}:svg:{}",
                self.id,
                hash_of(&markup)
            )))
            .when_some(label, |this, label| {
                this.role(Role::Image).aria_label(label)
            })
            .into_any_element()
    }

    /// Markdown drawn as the client draws documents, with text matching
    /// `marks` drawn as links that send `click` with the text (section 5.7).
    fn markdown(
        &self,
        element: &Element,
        element_id: ElementId,
        refinement: StyleRefinement,
        inner: &Within,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let text = element.text();
        let marks = element
            .attribute("marks")
            .filter(|pattern| pattern.len() <= 1024)
            .and_then(|pattern| regex::Regex::new(pattern).ok());
        let source = match &marks {
            Some(marks) => mark_links(&text, marks),
            None => text.clone(),
        };
        let key = format!("{element_id:?}");
        // Made anew when fonts were added since, which its laid-out text
        // would not use.
        let generation = crate::shared::late_fonts::generation(cx);
        let (state, marked) = {
            let mut markdowns = self.markdowns.borrow_mut();
            match markdowns.get(&key) {
                Some((known, state, marked, made)) if *known == source && *made == generation => {
                    (state.clone(), marked.clone())
                }
                Some((_, state, _, made)) if *made == generation => {
                    let state = state.clone();
                    state.update(cx, |state, cx| state.set_text(&source, cx));
                    markdowns.insert(
                        key.clone(),
                        (source.clone(), state.clone(), None, generation),
                    );
                    (state, None)
                }
                _ => {
                    let state = cx.new(|cx| TextViewState::markdown(&source, cx).selectable(true));
                    markdowns.insert(
                        key.clone(),
                        (source.clone(), state.clone(), None, generation),
                    );
                    (state, None)
                }
            }
        };
        // Marked text takes the background of its class, once the text's
        // parse has landed.
        if marks.is_some() && marked.as_deref() != Some(source.as_str()) {
            let rendered = state.read(cx).rendered_text();
            if rendered.source() == source {
                let mut steps = inner.steps.clone();
                steps.push(Step {
                    tag: "span".into(),
                    attributes: element
                        .attribute("mark-class")
                        .map(|class| vec![("class".to_owned(), class.to_owned())])
                        .unwrap_or_default(),
                    states: States::NONE,
                });
                let style = self.style_of(&steps, inner.font, cx);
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
                    entry.2 = Some(source.clone());
                }
            }
        }
        let target = element.id().map(str::to_owned);
        let view = cx.entity().downgrade();
        let granted_view = view.clone();
        let mut container = div().id(element_id);
        container.style().refine(&refinement);
        let text_view = TextView::new(&state);
        container
            .child(
                text_view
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
                            .update(cx, |this, cx| this.follow(&url, window, cx))
                            .ok();
                    })
                    .image_source(crate::shared::links::image_source),
            )
            .into_any_element()
    }

    /// A long list, drawn as it is scrolled: its template filled with each
    /// item it shows (section 5.7).
    fn list(
        &self,
        element: &Element,
        element_id: ElementId,
        refinement: StyleRefinement,
        inner: &Within,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(id) = element.id().map(str::to_owned) else {
            return div().into_any_element();
        };
        let path = element.attribute("items").unwrap_or_default();
        let items: Vec<Value> = self
            .data
            .pointer(&format!("/{}", path.replace('.', "/")))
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
        let within = inner.clone();
        let mut container = div().id(element_id).flex().flex_col();
        container.style().refine(&refinement);
        container
            .child(
                list(state, move |index, _, cx| {
                    let item = items.get(index).cloned().unwrap_or(Value::Null);
                    view.update(cx, |this, cx| this.list_item(&template, item, &within, cx))
                        .unwrap_or_else(|_| div().into_any_element())
                })
                .flex_grow(1.)
                .min_h(px(100.)),
            )
            .into_any_element()
    }

    fn list_item(
        &mut self,
        template: &str,
        item: Value,
        within: &Within,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let data = json!({ "item": item });
        let theme = super::view_theme(cx);
        let Ok(html) = self
            .templates
            .fill(template, &data, crate::i18n::current().tag(), &theme)
        else {
            return div().into_any_element();
        };
        let nodes = markup::parse(&html, &mut Vec::new());
        div()
            .children(self.flow(&nodes, within, cx))
            .into_any_element()
    }

    /// A timer or a clock, drawn by the client each second.
    fn clock(&self, element: &Element, refinement: StyleRefinement) -> AnyElement {
        let now = now_millis();
        let format = element.attribute("format").unwrap_or("%H:%M:%S");
        let text = if element.tag == "refmd-clock" {
            super::template::format_local(now, format)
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

    /// Keeps a second's tick going while the view has timers or clocks, and
    /// sends `end` when a countdown reaches zero.
    fn tick(&mut self, cx: &mut Context<Self>) {
        let mut timers = Vec::new();
        collect_timers(&self.markup, &mut timers);
        if timers.is_empty() {
            self.ticking = None;
            return;
        }
        let now = now_millis();
        for (id, until) in timers {
            if let (Some(id), Some(until)) = (id, until)
                && until <= now
                && self
                    .open
                    .insert(format!("ended:{id}:{until}"), true)
                    .is_none()
            {
                self.event(&id, "end", Value::Null, cx);
            }
        }
        if self.ticking.is_none() {
            self.ticking = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            }));
        }
    }

    /// The pane header's buttons of a view in a tab: the plugin, the
    /// action, its title, and its icon.
    pub fn actions(&self) -> &[(String, String, Value)] {
        &self.actions
    }
}

/// Whether the element holds the element with `id`.
fn holds(element: &Element, id: &str) -> bool {
    element.children.iter().any(|child| match child {
        Node::Element(child) => child.id() == Some(id) || holds(child, id),
        Node::Text(_) => false,
    })
}

/// The prefix of the links that marked text is drawn as.
const MARK_LINK: &str = "refmd-mark:";

/// Markdown with each match of `marks`, outside code, made a link to
/// itself, so that the Markdown view draws it as a link and reports clicks.
fn mark_links(text: &str, marks: &regex::Regex) -> String {
    let mut out = String::new();
    let mut in_fence = false;
    for line in text.split_inclusive('\n') {
        if line.trim_start().starts_with("```") || line.trim_start().starts_with("~~~") {
            in_fence = !in_fence;
            out.push_str(line);
            continue;
        }
        if in_fence {
            out.push_str(line);
            continue;
        }
        let mut last = 0;
        let mut in_code = false;
        let mut code_spans = Vec::new();
        for (index, c) in line.char_indices() {
            if c == '`' {
                in_code = !in_code;
            }
            if in_code {
                code_spans.push(index);
            }
        }
        for found in marks.find_iter(line) {
            if code_spans
                .iter()
                .any(|at| (found.start()..found.end()).contains(at))
            {
                continue;
            }
            out.push_str(&line[last..found.start()]);
            let matched = found.as_str();
            let escaped = matched.replace('[', "\\[").replace(']', "\\]");
            out.push_str(&format!("[{escaped}]({MARK_LINK}{})", mark_encode(matched)));
            last = found.end();
        }
        out.push_str(&line[last..]);
    }
    out
}

/// The ranges of the marked texts in Markdown that [`mark_links`] wrote: the
/// text inside each link's brackets.
fn mark_ranges(source: &str) -> Vec<std::ops::Range<usize>> {
    let mut ranges = Vec::new();
    let mut from = 0;
    while let Some(at) = source[from..].find(&format!("]({MARK_LINK}")) {
        let end = from + at;
        // The opening bracket, skipping escaped ones.
        let mut start = end;
        let bytes = source.as_bytes();
        while start > 0 {
            start -= 1;
            if bytes[start] == b'[' && (start == 0 || bytes[start - 1] != b'\\') {
                break;
            }
        }
        if bytes.get(start) == Some(&b'[') {
            ranges.push(start + 1..end);
        }
        from = end + 2;
    }
    ranges
}

fn mark_encode(text: &str) -> String {
    text.bytes().map(|byte| format!("{byte:02x}")).collect()
}

fn unmark(encoded: &str) -> String {
    let bytes: Vec<u8> = (0..encoded.len() / 2)
        .filter_map(|index| u8::from_str_radix(&encoded[index * 2..index * 2 + 2], 16).ok())
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

fn now_millis() -> i64 {
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_millis() as i64)
    }
    #[cfg(target_arch = "wasm32")]
    {
        js_sys::Date::now() as i64
    }
}

/// A duration in milliseconds, with `%H`, `%M`, and `%S` fields.
fn elapsed(milliseconds: i64, format: &str) -> String {
    let seconds = milliseconds / 1000;
    format
        .replace("%H", &format!("{:02}", seconds / 3600))
        .replace("%M", &format!("{:02}", seconds % 3600 / 60))
        .replace("%S", &format!("{:02}", seconds % 60))
}

/// Lengths relative to the font size and the view, in pixels.
fn resolve(style: &mut PartStyle, font: f32, view: (f32, f32)) {
    let one = |length: &mut Option<Length>| {
        if let Some(value) = length {
            *value = value.resolve(font, view);
        }
    };
    for side in style.padding.iter_mut() {
        one(side);
    }
    for side in style.margin.iter_mut() {
        one(side);
    }
    for side in style.inset.iter_mut() {
        one(side);
    }
    for length in [
        &mut style.row_gap,
        &mut style.column_gap,
        &mut style.width,
        &mut style.height,
        &mut style.min_width,
        &mut style.min_height,
        &mut style.max_width,
        &mut style.max_height,
        &mut style.flex_basis,
    ] {
        one(length);
    }
}

/// The text styles of an element, for a span of text.
fn highlight(style: &PartStyle) -> HighlightStyle {
    use crate::shared::theme_values::TextDecoration;
    HighlightStyle {
        color: style.color,
        font_weight: style.font_weight.map(FontWeight),
        font_style: style.italic.map(|italic| {
            if italic {
                FontStyle::Italic
            } else {
                FontStyle::Normal
            }
        }),
        background_color: match &style.background {
            Some(crate::shared::theme_values::Background::Color(color)) => Some(*color),
            _ => None,
        },
        underline: matches!(style.text_decoration, Some(TextDecoration::Underline)).then(|| {
            UnderlineStyle {
                thickness: px(1.),
                ..Default::default()
            }
        }),
        strikethrough: matches!(style.text_decoration, Some(TextDecoration::LineThrough)).then(
            || StrikethroughStyle {
                thickness: px(1.),
                ..Default::default()
            },
        ),
        ..Default::default()
    }
}

/// Runs of whitespace as one space, as HTML draws text.
fn collapse(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut space = false;
    for c in text.chars() {
        if c.is_whitespace() && c != '\u{a0}' {
            if !space {
                out.push(' ');
            }
            space = true;
        } else {
            out.push(c);
            space = false;
        }
    }
    out
}

/// The spans measured on the text before its whitespace collapsed, moved
/// onto the collapsed text by their content, in order.
fn remap(
    spans: &[(std::ops::Range<usize>, HighlightStyle, String)],
    text: &str,
) -> Vec<(std::ops::Range<usize>, HighlightStyle)> {
    let mut out = Vec::new();
    let mut from = 0;
    // Inner spans come first; each is found from where its outer one could
    // start, which is no later than its own start.
    for (_, style, content) in spans {
        let content = collapse(content);
        let content = content.trim();
        if content.is_empty() || *style == HighlightStyle::default() {
            continue;
        }
        if let Some(found) = text[from.min(text.len())..]
            .find(content)
            .map(|at| at + from)
        {
            out.push((found..found + content.len(), *style));
            from = found;
        } else if let Some(found) = text.find(content) {
            out.push((found..found + content.len(), *style));
        }
    }
    out.sort_by_key(|(range, _)| (range.start, std::cmp::Reverse(range.end)));
    out
}

fn find_range(text: &str, content: &str) -> Option<std::ops::Range<usize>> {
    let content = collapse(content);
    let content = content.trim();
    (!content.is_empty())
        .then(|| text.find(content).map(|at| at..at + content.len()))
        .flatten()
}

/// Whether an element is drawn as a block, by its tag, unless its style
/// says otherwise.
fn is_block_tag(tag: &str) -> bool {
    matches!(
        tag,
        "div"
            | "section"
            | "article"
            | "aside"
            | "header"
            | "footer"
            | "main"
            | "nav"
            | "form"
            | "figure"
            | "figcaption"
            | "p"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "ul"
            | "ol"
            | "li"
            | "blockquote"
            | "pre"
            | "hr"
            | "details"
            | "refmd-markdown"
            | "refmd-list"
            | "refmd-editor"
            | "refmd-canvas"
            | "textarea"
    )
}

fn is_block(element: &Element, style: &PartStyle) -> bool {
    match style.display {
        Some(CssDisplay::Block | CssDisplay::Flex | CssDisplay::Grid) => true,
        Some(CssDisplay::None) => true,
        None => is_block_tag(&element.tag),
    }
}

/// The fields of the markup: identifier, value, placeholder, whether
/// hidden as typed, and whether of several lines.
fn collect_fields(nodes: &[Node], out: &mut Vec<(String, String, String, bool, bool)>) {
    for node in nodes {
        let Node::Element(element) = node else {
            continue;
        };
        let text_input = element.tag == "input"
            && !matches!(element.attribute("type"), Some("checkbox" | "radio"));
        if (text_input || matches!(element.tag.as_str(), "textarea" | "refmd-editor"))
            && let Some(id) = element.id()
        {
            let value = element
                .attribute("value")
                .map(str::to_owned)
                .unwrap_or_else(|| element.text());
            out.push((
                id.to_owned(),
                value,
                element
                    .attribute("placeholder")
                    .unwrap_or_default()
                    .to_owned(),
                element.attribute("type") == Some("password"),
                matches!(element.tag.as_str(), "textarea" | "refmd-editor"),
            ));
        }
        collect_fields(&element.children, out);
    }
}

fn collect_timers(nodes: &[Node], out: &mut Vec<(Option<String>, Option<i64>)>) {
    for node in nodes {
        let Node::Element(element) = node else {
            continue;
        };
        if matches!(element.tag.as_str(), "refmd-timer" | "refmd-clock") {
            out.push((
                element.id().map(str::to_owned),
                element
                    .attribute("until")
                    .and_then(|value| value.parse().ok()),
            ));
        }
        collect_timers(&element.children, out);
    }
}

/// The drop targets that take `kind`: identifier, label, and the
/// identifiers of their children.
fn collect_targets(nodes: &[Node], kind: &str, out: &mut Vec<(String, String, Vec<String>)>) {
    for node in nodes {
        let Node::Element(element) = node else {
            continue;
        };
        if let (Some(id), Some(kinds)) = (element.id(), element.attribute("data-drop"))
            && kinds.split_ascii_whitespace().any(|own| own == kind)
        {
            let label = element
                .attribute("aria-label")
                .map(str::to_owned)
                .or_else(|| {
                    element.children.iter().find_map(|child| match child {
                        Node::Element(heading) if heading.tag.starts_with('h') => {
                            Some(heading.text().trim().to_owned())
                        }
                        _ => None,
                    })
                })
                .unwrap_or_else(|| id.to_owned());
            let children = element
                .children
                .iter()
                .filter_map(|child| match child {
                    Node::Element(child) if child.has("data-drag") => child.id().map(str::to_owned),
                    _ => None,
                })
                .collect();
            out.push((id.to_owned(), label, children));
        }
        collect_targets(&element.children, kind, out);
    }
}

/// The form a field is in, if it is in one with an identifier.
fn form_of(nodes: &[Node], field: &str) -> Option<String> {
    fn search(nodes: &[Node], field: &str, form: Option<&str>) -> Option<Option<String>> {
        for node in nodes {
            let Node::Element(element) = node else {
                continue;
            };
            if element.id() == Some(field) {
                return Some(form.map(str::to_owned));
            }
            let form = if element.tag == "form" {
                element.id().or(form)
            } else {
                form
            };
            if let Some(found) = search(&element.children, field, form) {
                return Some(found);
            }
        }
        None
    }
    search(nodes, field, None).flatten()
}

fn radio_group(nodes: &[Node], group: &str) -> Vec<String> {
    let mut out = Vec::new();
    fn walk(nodes: &[Node], group: &str, out: &mut Vec<String>) {
        for node in nodes {
            let Node::Element(element) = node else {
                continue;
            };
            if element.tag == "input"
                && element.attribute("type") == Some("radio")
                && element.attribute("name") == Some(group)
                && let Some(id) = element.id()
            {
                out.push(id.to_owned());
            }
            walk(&element.children, group, out);
        }
    }
    walk(nodes, group, &mut out);
    out
}

/// A control's name for screen readers: `aria-label`, `title`, the label
/// for it, its placeholder, or its text.
fn accessible_name(element: &Element, nodes: &[Node]) -> String {
    if let Some(label) = element
        .attribute("aria-label")
        .or(element.attribute("title"))
    {
        return label.to_owned();
    }
    if let Some(id) = element.id() {
        fn label_for(nodes: &[Node], id: &str) -> Option<String> {
            for node in nodes {
                let Node::Element(element) = node else {
                    continue;
                };
                if element.tag == "label" && element.attribute("for") == Some(id) {
                    return Some(element.text().trim().to_owned());
                }
                if let Some(found) = label_for(&element.children, id) {
                    return Some(found);
                }
            }
            None
        }
        if let Some(label) = label_for(nodes, id) {
            return label;
        }
    }
    element
        .attribute("placeholder")
        .map(str::to_owned)
        .unwrap_or_else(|| element.text().trim().to_owned())
}

/// The position of an element among its siblings of the same kind.
fn element_position(element: &Element, nodes: &[Node]) -> Option<usize> {
    fn search(nodes: &[Node], wanted: &Element) -> Option<usize> {
        let siblings: Vec<&Element> = nodes
            .iter()
            .filter_map(|node| match node {
                Node::Element(element) => Some(element),
                Node::Text(_) => None,
            })
            .collect();
        if let Some(index) = siblings
            .iter()
            .position(|sibling| std::ptr::eq(*sibling, wanted) || *sibling == wanted)
        {
            return Some(
                siblings[..index]
                    .iter()
                    .filter(|sibling| sibling.tag == wanted.tag)
                    .count(),
            );
        }
        siblings
            .iter()
            .find_map(|sibling| search(&sibling.children, wanted))
    }
    search(nodes, element)
}

/// The items of a `refmd-menu`: identifier and label, or `None` for a
/// separator.
fn menu_items(menu: &Element) -> Vec<Option<(String, String)>> {
    menu.children
        .iter()
        .filter_map(|child| match child {
            Node::Element(item) if item.tag == "button" => Some(Some((
                item.id().unwrap_or_default().to_owned(),
                item.text().trim().to_owned(),
            ))),
            Node::Element(rule) if rule.tag == "hr" => Some(None),
            _ => None,
        })
        .collect()
}

fn fill_menu(
    mut menu: PopupMenu,
    items: &[Option<(String, String)>],
    view: &WeakEntity<PluginView>,
) -> PopupMenu {
    for item in items {
        match item {
            Some((id, label)) => {
                let view = view.clone();
                let id = id.clone();
                menu = menu.item(PopupMenuItem::new(label.clone()).on_click(move |_, _, cx| {
                    view.update(cx, |this, cx| this.press(&id, cx)).ok();
                }));
            }
            None => menu = menu.separator(),
        }
    }
    menu
}

/// The roles markup may give.
fn role_of(role: &str) -> Option<Role> {
    Some(match role {
        "button" => Role::Button,
        "list" => Role::List,
        "listitem" => Role::ListItem,
        "heading" => Role::Heading,
        "group" => Role::Group,
        "region" => Role::Region,
        "img" => Role::Image,
        "link" => Role::Link,
        "alert" => Role::Alert,
        "status" => Role::Status,
        "tab" => Role::Tab,
        "tablist" => Role::TabList,
        "dialog" => Role::Dialog,
        "navigation" => Role::Navigation,
        _ => return None,
    })
}

/// A key's name as `data-keys` writes it: `Enter`, `ArrowDown`, `Ctrl+K`.
fn key_name(keystroke: &Keystroke) -> String {
    let key = match keystroke.key.as_str() {
        "enter" => "Enter".to_owned(),
        "escape" => "Escape".to_owned(),
        "space" => "Space".to_owned(),
        "tab" => "Tab".to_owned(),
        "backspace" => "Backspace".to_owned(),
        "delete" => "Delete".to_owned(),
        "up" => "ArrowUp".to_owned(),
        "down" => "ArrowDown".to_owned(),
        "left" => "ArrowLeft".to_owned(),
        "right" => "ArrowRight".to_owned(),
        "home" => "Home".to_owned(),
        "end" => "End".to_owned(),
        "pageup" => "PageUp".to_owned(),
        "pagedown" => "PageDown".to_owned(),
        other => other.to_uppercase(),
    };
    let mut name = String::new();
    if keystroke.modifiers.control {
        name.push_str("Ctrl+");
    }
    if keystroke.modifiers.alt {
        name.push_str("Alt+");
    }
    if keystroke.modifiers.shift {
        name.push_str("Shift+");
    }
    if keystroke.modifiers.platform {
        name.push_str("Meta+");
    }
    name.push_str(&key);
    name
}

impl Render for PluginView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_fields(window, cx);
        self.tick(cx);
        self.focused_field = self
            .fields
            .iter()
            .find(|(_, field)| field.state.focused(window, cx))
            .map(|(id, _)| id.clone());
        let size = self.size.clone();
        let within = Within {
            steps: Vec::new(),
            font: BASE_FONT,
            pre: false,
        };
        let children = self.flow(&self.markup.clone(), &within, cx);
        if let Some(target) = self.wanted_scroll.take()
            && let Some(handle) = self.focus.borrow().get(&target)
        {
            let _ = handle;
        }
        // Views that fill their place scroll in it, and are measured by it.
        let fills = matches!(
            self.place,
            "document" | "tab" | "sidebar" | "left" | "preview" | "fullscreen" | "attachment"
        );
        let inline_place = matches!(self.place, "status" | "widget" | "inline");
        div()
            .id(self.id.clone())
            .test_support()
            .when(!inline_place, |this| this.w_full())
            .when(fills, |this| {
                this.size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
            })
            .text_size(px(BASE_FONT * f32::from(cx.theme().font_size) / 16.))
            .child(
                canvas(
                    move |bounds, _, _| {
                        size.set((f32::from(bounds.size.width), f32::from(bounds.size.height)));
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .relative()
            .child(
                div()
                    .when(!inline_place, |this| this.w_full())
                    .when(fills, |this| this.min_h_full())
                    .children(children),
            )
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
