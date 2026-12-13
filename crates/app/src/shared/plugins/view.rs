//! Plugin views (docs/plugins.md, section 5): a plugin answers with data and
//! a template's name; the client fills the template (`template.rs`), reads
//! the markup (`markup.rs`), styles it with the client's default
//! stylesheet, the plugin's stylesheet, `style` attributes, and the theme,
//! and draws it here with its own components. What the user does is sent as
//! `view.event`; the plugin answers with a whole view or with updates, and
//! what the user did with elements that keep their identifiers stays.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::hash::Hasher as _;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::input::{InputState, TextareaState};
use gpui_kit::component::label::Label;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::text::TextViewState;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::Host;
pub use super::localized;
use super::markup::{self, Element, Node};
use super::template::Templates;
use crate::shared::theme_style::{PartStyle, States, Stylesheet, Vocabulary};
use crate::shared::theme_values::{Display as CssDisplay, Length};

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
    /// Monotonic counter incremented whenever `self.data` is replaced by a
    /// plugin answer (used by `PluginCanvas` to avoid reverting local edits
    /// against stale data while an async event is in flight).
    pub(super) data_revision: u64,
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
    /// Decoded attachment images belonging to `self.document`, keyed by
    /// normalized relative path (`attachments/<name>`).
    attachment_images: Arc<Mutex<HashMap<String, Arc<Image>>>>,
    /// Incremented whenever `attachment_images` updates so cached markdown
    /// views redraw images.
    attachment_generation: u64,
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

#[derive(Default)]
struct SpanCollector {
    text: String,
    spans: Vec<(std::ops::Range<usize>, HighlightStyle, String)>,
    clicks: Vec<(String, String)>,
}

struct InteractiveStyles {
    base: StyleRefinement,
    hover: Option<StyleRefinement>,
    active: Option<StyleRefinement>,
}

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
            data_revision: 0,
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
            attachment_images: Arc::default(),
            attachment_generation: 0,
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

    /// A small inline view returned by `inline.render` (section 6.4).
    pub fn inline(
        host: Host,
        plugin: impl Into<String>,
        view: impl Into<String>,
        document: String,
        answer: Value,
        id: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self::blank(
            host,
            plugin.into(),
            view.into(),
            "inline",
            Some(document),
            id.into(),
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

    /// A view of a sidebar editor pane, carrying both the active workspace
    /// (so document-type plugins can resolve their workspace documents) and
    /// the active document.
    #[allow(clippy::too_many_arguments)]
    pub fn open_pane(
        host: Host,
        plugin: impl Into<String>,
        view: impl Into<String>,
        workspace: Option<String>,
        document: Option<String>,
        editable: bool,
        id: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self::blank(
            host,
            plugin.into(),
            view.into(),
            "pane",
            document,
            id.into(),
            cx,
        );
        this.workspace = workspace;
        this.editable = editable;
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

    /// Caches a decrypted image attachment of this view's document so
    /// `<refmd-markdown>` can draw `![alt](./attachments/...)` inline.
    pub fn insert_attachment_image(
        &mut self,
        key: String,
        image: Arc<Image>,
        cx: &mut Context<Self>,
    ) {
        if let Ok(mut map) = self.attachment_images.lock() {
            map.insert(key, image);
        }
        self.attachment_generation = self.attachment_generation.wrapping_add(1);
        cx.notify();
    }

    /// Whether this view renders a user document through an official bundled
    /// document-type plugin (e.g. Journal, Slides, Canvas), so its
    /// `<refmd-markdown>` follows the standard document link policy (C11:
    /// confirmation dialog on external links + document attachments).
    pub(crate) fn is_official_document_view(&self) -> bool {
        (self.document.is_some() || self.place == "pane")
            && self.host.installed().into_iter().any(|installed| {
                installed.id == self.plugin
                    && installed.official
                    && !installed.manifest.contributes.document_types.is_empty()
            })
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

    /// Shows the view for another document and workspace, as a pane does.
    pub fn set_pane_context(
        &mut self,
        workspace: Option<String>,
        document: Option<String>,
        editable: bool,
        cx: &mut Context<Self>,
    ) {
        if self.workspace != workspace || self.document != document || self.editable != editable {
            self.workspace = workspace;
            self.document = document;
            self.editable = editable;
            self.reopen(cx);
        }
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
    #[cfg(test)]
    pub fn markup(&self) -> &[Node] {
        &self.markup
    }

    /// The text of the markup, for tests.
    #[cfg(test)]
    pub fn text(&self) -> String {
        Element {
            tag: "div".into(),
            attributes: Vec::new(),
            children: self.markup.clone(),
        }
        .text()
    }

    #[cfg(test)]
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    #[cfg(test)]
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
}

mod controls;
mod render;
mod state;

#[path = "view_helpers.rs"]
mod helpers;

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
