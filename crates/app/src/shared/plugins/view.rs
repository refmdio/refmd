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
use std::sync::{Arc, LazyLock, Mutex};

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
use crate::shared::theme_style::{
    InlineStyle, PartStyle, States, Stylesheet, Variables, Vocabulary,
};
use crate::shared::theme_values::{Display as CssDisplay, Length};
use sha2::{Digest as _, Sha256};

/// The width diagrams and images are drawn for.
pub const RENDER_WIDTH: u32 = 720;

/// The most elements a view draws; longer lists are `refmd-list`.
const MAX_ELEMENTS: usize = 50_000;

/// The client's default stylesheet for the elements of plugin views
/// (section 5.6), written with the theme's variables.
pub const DEFAULT_STYLESHEET: &str = include_str!("default.css");

/// The size of text in plugin views, before their stylesheets.
const BASE_FONT: f32 = 14.;

/// Small bounded LRU cache with optional total-byte budget.
struct LruCache<K, V> {
    entries: HashMap<K, (V, usize)>,
    order: Vec<K>,
    max_entries: usize,
    max_bytes: usize,
    total_bytes: usize,
}

impl<K: Eq + std::hash::Hash + Clone, V: Clone> LruCache<K, V> {
    fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: Vec::new(),
            max_entries,
            max_bytes,
            total_bytes: 0,
        }
    }

    fn get(&mut self, key: &K) -> Option<V> {
        let value = self.entries.get(key)?.0.clone();
        if let Some(pos) = self.order.iter().position(|existing| existing == key) {
            self.order.remove(pos);
            self.order.push(key.clone());
        }
        Some(value)
    }

    fn insert(&mut self, key: K, value: V, bytes: usize) {
        if self.max_bytes != usize::MAX && bytes > self.max_bytes {
            return;
        }
        if let Some((_, old_bytes)) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(old_bytes);
            if let Some(pos) = self.order.iter().position(|existing| existing == &key) {
                self.order.remove(pos);
            }
        }
        while (self.entries.len() >= self.max_entries
            || (self.max_bytes != usize::MAX
                && self.total_bytes.saturating_add(bytes) > self.max_bytes))
            && !self.order.is_empty()
        {
            let oldest = self.order.remove(0);
            if let Some((_, evicted_bytes)) = self.entries.remove(&oldest) {
                self.total_bytes = self.total_bytes.saturating_sub(evicted_bytes);
            }
        }
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.entries.insert(key.clone(), (value, bytes));
        self.order.push(key);
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
        self.total_bytes = 0;
    }
}

type SvgCacheEntry = Option<(Arc<Image>, f32, f32)>;

thread_local! {
    /// Stylesheets by plugin and text: the plugin's and the default for its
    /// views (bounded LRU; inline `style="..."` never enters this cache).
    static SHEETS: RefCell<LruCache<(String, u64), Rc<Stylesheet>>> =
        RefCell::new(LruCache::new(64, 16 * 1024 * 1024));
    /// Parsed inline `style="..."` declaration lists keyed by exact string
    /// (bounded LRU, preventing cross-plugin hash collisions).
    static INLINE_STYLES: RefCell<LruCache<String, Rc<InlineStyle>>> =
        RefCell::new(LruCache::new(256, 256 * 1024));
    /// Templates by plugin and a hash of its templates and messages (bounded LRU).
    static TEMPLATES: RefCell<LruCache<(String, u64), Rc<Templates>>> =
        RefCell::new(LruCache::new(64, 32 * 1024 * 1024));
    /// Compiled `marks` regular expressions for `<refmd-markdown>` (bounded LRU).
    static MARKS_REGEX: RefCell<LruCache<String, Option<Rc<regex::Regex>>>> =
        RefCell::new(LruCache::new(128, 8 * 1024 * 1024));
    /// Sanitized inline `<svg>` images keyed by SHA-256 of raw markup (bounded LRU).
    static SVG_IMAGE_CACHE: RefCell<LruCache<[u8; 32], SvgCacheEntry>> =
        RefCell::new(LruCache::new(128, 16 * 1024 * 1024));
}

/// Bounded per-plugin diagnostic reports (template failures, markup drops,
/// stylesheet issues) surfaced in the Plugins settings panel (`docs/plugins.md`).
static PLUGIN_REPORTS: LazyLock<Mutex<HashMap<String, Vec<String>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

const MAX_REPORT_PLUGINS: usize = 64;
const MAX_REPORT_LINES_PER_PLUGIN: usize = 200;
const MAX_REPORT_LINE_BYTES: usize = 512;
/// Maximum number of `<refmd-list>` rows cached per list (LRU-evicted).
const MAX_LIST_ROW_CACHE: usize = 128;
/// Maximum number of `<refmd-list>` row DOM elements allowed per rendered row.
const MAX_LIST_ROW_ELEMENTS: usize = 2_000;
/// Maximum number of header actions a plugin view answer may declare.
const MAX_VIEW_ACTIONS: usize = 8;
/// Maximum character length of a plugin view's dynamic title.
const MAX_VIEW_TITLE_CHARS: usize = 120;
/// Maximum character length of a plugin view header action label.
const MAX_VIEW_ACTION_LABEL_CHARS: usize = 64;
/// Maximum number of trigger bounds retained per view.
const MAX_TRIGGER_BOUNDS: usize = 256;

/// Records deduplicated, byte-bounded diagnostic lines for `plugin` in the
/// shared report store.
pub(crate) fn record_plugin_report(plugin: &str, lines: impl IntoIterator<Item = String>) {
    let Ok(mut reports) = PLUGIN_REPORTS.lock() else {
        return;
    };
    if !reports.contains_key(plugin) && reports.len() >= MAX_REPORT_PLUGINS {
        return;
    }
    let bucket = reports.entry(plugin.to_owned()).or_default();
    for raw in lines {
        if bucket.len() >= MAX_REPORT_LINES_PER_PLUGIN {
            break;
        }
        let line = helpers::truncate_report_line(raw, MAX_REPORT_LINE_BYTES);
        if !bucket.contains(&line) {
            bucket.push(line);
        }
    }
}

/// Returns recorded diagnostic report lines for `plugin`.
pub(crate) fn plugin_report(plugin: &str) -> Vec<String> {
    PLUGIN_REPORTS
        .lock()
        .ok()
        .and_then(|reports| reports.get(plugin).cloned())
        .unwrap_or_default()
}

/// Clears recorded diagnostic report lines for `plugin`.
pub(crate) fn clear_plugin_report(plugin: &str) {
    if let Ok(mut reports) = PLUGIN_REPORTS.lock() {
        reports.remove(plugin);
    }
}

/// Formats stylesheet report diagnostics into human-readable lines.
fn format_style_report(report: &crate::shared::theme_style::StyleReport) -> Vec<String> {
    use crate::shared::theme_style::Issue;
    let mut lines = Vec::new();
    for name in &report.unknown_names {
        lines.push(format!("style.css: unknown part {name:?}"));
    }
    for (line, issue) in &report.issues {
        let msg = match issue {
            Issue::Selector(s) => format!("style.css:{line}: unsupported selector {s:?}"),
            Issue::Property(p) => format!("style.css:{line}: unsupported property {p:?}"),
            Issue::Value(v) => format!("style.css:{line}: unsupported value {v:?}"),
            Issue::AtRule(r) => format!("style.css:{line}: unsupported at-rule {r:?}"),
        };
        lines.push(msg);
    }
    lines
}

/// Clears cached plugin stylesheets, inline styles, templates, regexes,
/// sanitized SVGs, SVG icons, and recorded diagnostic reports (on sign-out or
/// account switch).
pub(crate) fn clear_caches() {
    SHEETS.with(|sheets| sheets.borrow_mut().clear());
    INLINE_STYLES.with(|inline| inline.borrow_mut().clear());
    TEMPLATES.with(|templates| templates.borrow_mut().clear());
    MARKS_REGEX.with(|regexes| regexes.borrow_mut().clear());
    SVG_IMAGE_CACHE.with(|svgs| svgs.borrow_mut().clear());
    super::icon::clear_svg_icons();
    if let Ok(mut reports) = PLUGIN_REPORTS.lock() {
        reports.clear();
    }
}

/// Returns a cached compiled regex for `<refmd-markdown marks="...">` with
/// bounded NFA/DFA memory limits.
pub(super) fn marks_regex(pattern: &str) -> Option<Rc<regex::Regex>> {
    MARKS_REGEX.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(entry) = cache.get(&pattern.to_owned()) {
            return entry;
        }
        let compiled = regex::RegexBuilder::new(pattern)
            .size_limit(512 * 1024)
            .dfa_size_limit(512 * 1024)
            .build()
            .ok()
            .map(Rc::new);
        cache.insert(
            pattern.to_owned(),
            compiled.clone(),
            pattern.len().saturating_add(1024),
        );
        compiled
    })
}

/// Returns a cached parsed inline `style="..."` declaration list.
pub(super) fn inline_style(text: &str) -> Rc<InlineStyle> {
    let key = text.to_owned();
    INLINE_STYLES.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(cached) = cache.get(&key) {
            return cached;
        }
        let parsed = Rc::new(InlineStyle::parse(text));
        cache.insert(key, parsed.clone(), text.len().saturating_add(64));
        parsed
    })
}

/// Returns a cached sanitized inline SVG image and its intrinsic `(width, height)`.
pub(super) fn cached_inline_svg(markup: &str) -> Option<(Arc<Image>, f32, f32)> {
    let key: [u8; 32] = Sha256::digest(markup.as_bytes()).into();
    SVG_IMAGE_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(entry) = cache.get(&key) {
            return entry;
        }
        let entry = refmd_plugins::sanitize::sanitize_svg(markup)
            .ok()
            .map(|clean| {
                let (width, height) = svg_size(&clean);
                let bytes = clean.into_bytes();
                let image = Arc::new(gpui_kit::Image::from_bytes(
                    gpui_kit::ImageFormat::Svg,
                    bytes,
                ));
                (image, width, height)
            });
        let byte_len = entry.as_ref().map_or(0, |(img, _, _)| img.bytes().len());
        cache.insert(key, entry.clone(), byte_len);
        entry
    })
}

fn hash_of(text: &impl std::hash::Hash) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

/// A stylesheet of `plugin`'s views, parsed once per text.
fn sheet(plugin: &str, text: &str) -> Rc<Stylesheet> {
    let key = (plugin.to_owned(), hash_of(&text));
    SHEETS.with(|sheets| {
        let mut sheets = sheets.borrow_mut();
        if let Some(cached) = sheets.get(&key) {
            return cached;
        }
        let parsed = Rc::new(Stylesheet::parse_for_plugin(
            text,
            &Vocabulary::version(1),
            plugin,
        ));
        sheets.insert(key, parsed.clone(), text.len().saturating_add(256));
        parsed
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
    let approx_bytes: usize = sources
        .values()
        .map(String::len)
        .chain(messages.values().flat_map(|m| m.values().map(String::len)))
        .sum();
    let key = (plugin.to_owned(), hash_of(&(&sources, &messages)));
    TEMPLATES.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(cached) = cache.get(&key) {
            return cached;
        }
        let built = Rc::new(Templates::new(&sources, &messages));
        cache.insert(key, built.clone(), approx_bytes.saturating_add(512));
        built
    })
}

/// The intrinsic size of an SVG, from its `width` and `height` or its
/// `viewBox`, limited to the render width.
pub fn svg_size(svg: &str) -> (f32, f32) {
    let (mut width, mut height) =
        refmd_plugins::sanitize::svg_dimensions(svg).unwrap_or((RENDER_WIDTH as f32, 200.));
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

    fn is_composing(&self, window: &mut Window, cx: &mut App) -> bool {
        use gpui_kit::EntityInputHandler as _;
        match self {
            Self::Line(state) => state.update(cx, |state, cx| {
                state.marked_text_range(window, cx).is_some()
            }),
            Self::Area(state) => state.update(cx, |state, cx| {
                state.marked_text_range(window, cx).is_some()
            }),
        }
    }
}

/// Three-state optimistic control coordinator (`local`, `in_flight`, `synced`)
/// so user edits survive concurrent plugin answers, reconcile cleanly once
/// confirmed, and roll back on failed/timed-out events.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ControlState<T> {
    pub(super) local: T,
    pub(super) in_flight: Option<T>,
    pub(super) synced: T,
}

impl<T: Clone + PartialEq> ControlState<T> {
    pub(super) fn new(initial: T) -> Self {
        Self {
            local: initial.clone(),
            in_flight: None,
            synced: initial,
        }
    }

    pub(super) fn reconcile_from_markup(&mut self, value: T) {
        if self.local == self.synced && self.in_flight.is_none() {
            self.local = value.clone();
            self.synced = value;
        }
    }

    pub(super) fn begin_in_flight(&mut self) {
        if self.local != self.synced {
            self.in_flight = Some(self.local.clone());
        }
    }

    pub(super) fn commit_in_flight(&mut self) {
        if let Some(sent) = self.in_flight.take() {
            self.synced = sent;
        }
    }

    pub(super) fn rollback_in_flight(&mut self) {
        if let Some(sent) = self.in_flight.take()
            && self.local == sent
        {
            self.local = self.synced.clone();
        }
    }
}

/// A queued user interaction waiting to be dispatched in the serialized session.
pub(super) struct QueuedEvent {
    pub(super) target: String,
    pub(super) kind: String,
    pub(super) value: Value,
    pub(super) modifiers: Vec<String>,
}

struct Field {
    state: FieldState,
    /// Value currently in flight inside an active `view.event` request.
    in_flight: Option<String>,
    /// The value last confirmed by the plugin or received from it.
    synced: String,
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

/// Cached resolved styles for a [`PluginView`], invalidated only when dark
/// mode, contrast enforcement, theme stylesheet, theme variables, or relevant
/// viewport dimensions (breakpoints / viewport units) actually change.
pub(super) struct StyleMemo {
    initialized: bool,
    dark: bool,
    enforce_contrast: bool,
    width_tenths: i32,
    height_tenths: i32,
    /// `(<= w, < w)` partition pair so `< bp`, `== bp`, and `> bp` are all
    /// distinct buckets for both `min-width` and `max-width` media queries.
    breakpoint_bucket: (usize, usize),
    uses_viewport_units: bool,
    media_breakpoints: Vec<f32>,
    theme_ptr: usize,
    variables: Rc<Variables>,
    theme_sheet: Option<Rc<Stylesheet>>,
    selector_attrs: HashSet<String>,
    styles: HashMap<(u64, u32), Rc<PartStyle>>,
    interactive: HashMap<(u64, u32), (Option<StyleRefinement>, Option<StyleRefinement>)>,
}

impl Default for StyleMemo {
    fn default() -> Self {
        Self {
            initialized: false,
            dark: false,
            enforce_contrast: false,
            width_tenths: 0,
            height_tenths: 0,
            breakpoint_bucket: (0, 0),
            uses_viewport_units: false,
            media_breakpoints: Vec::new(),
            theme_ptr: 0,
            variables: Rc::new(Variables::default()),
            theme_sheet: None,
            selector_attrs: HashSet::new(),
            styles: HashMap::new(),
            interactive: HashMap::new(),
        }
    }
}

/// Cached `<refmd-markdown>` state for a single rendered markdown node.
pub(super) struct MarkdownEntry {
    pub(super) raw_text: String,
    pub(super) marks_pattern: Option<String>,
    pub(super) flags: u8,
    pub(super) source: String,
    pub(super) state: Entity<TextViewState>,
    pub(super) marked: Option<String>,
    pub(super) made: u64,
}

/// Cached parsed nodes for a single `<refmd-list>` row.
struct CachedListRow {
    fingerprint: u64,
    nodes: Rc<Vec<Node>>,
}

/// First-class virtualized store for a `<refmd-list>` element: owns the
/// shared `Rc<Vec<Value>>` slice (no per-frame cloning), stable keys, item
/// content hashes for minimal `ListState::splice` updates, and LRU key-scoped
/// row fragment caches.
struct ListStore {
    items: Rc<Vec<Value>>,
    keys: Vec<String>,
    item_hashes: Vec<u64>,
    key_to_index: HashMap<String, usize>,
    state: ListState,
    row_cache: HashMap<String, CachedListRow>,
    row_lru: VecDeque<String>,
}

impl ListStore {
    fn touch_lru(&mut self, key: &str) {
        if let Some(pos) = self.row_lru.iter().position(|k| k == key) {
            self.row_lru.remove(pos);
        }
        self.row_lru.push_back(key.to_owned());
    }

    fn insert_row_cache(&mut self, key: String, row: CachedListRow) -> Vec<String> {
        let mut evicted = Vec::new();
        if self.row_cache.contains_key(&key) {
            if let Some(pos) = self.row_lru.iter().position(|k| k == &key) {
                self.row_lru.remove(pos);
            }
        } else {
            while self.row_cache.len() >= MAX_LIST_ROW_CACHE {
                let Some(oldest) = self.row_lru.pop_front() else {
                    break;
                };
                if self.row_cache.remove(&oldest).is_some() {
                    evicted.push(oldest);
                }
            }
        }
        self.row_cache.insert(key.clone(), row);
        self.row_lru.push_back(key);
        evicted
    }

    fn remove_row_cache(&mut self, key: &str) {
        if self.row_cache.remove(key).is_some()
            && let Some(pos) = self.row_lru.iter().position(|k| k == key)
        {
            self.row_lru.remove(pos);
        }
    }
}

/// Overlay of structural metadata discovered inside cached `<refmd-list>`
/// rows, keyed by `(list_id, item_key)` so cache hits never clone and row
/// eviction/removal cleans up immediately.
#[derive(Default)]
struct RowIndexOverlay {
    by_row: HashMap<(String, String), Rc<helpers::StructuralIndex>>,
}

impl RowIndexOverlay {
    fn clear(&mut self) {
        self.by_row.clear();
    }

    fn insert(&mut self, list_id: &str, item_key: &str, index: Rc<helpers::StructuralIndex>) {
        self.by_row
            .insert((list_id.to_owned(), item_key.to_owned()), index);
    }

    fn remove(&mut self, row_key: &(String, String)) {
        self.by_row.remove(row_key);
    }

    fn retain_live(&mut self, stores: &HashMap<String, ListStore>) {
        self.by_row.retain(|(list_id, item_key), _| {
            stores
                .get(list_id)
                .is_some_and(|store| store.key_to_index.contains_key(item_key))
        });
    }
}

/// Cached pre-serialized parent context for `<refmd-list>` row templates:
/// `(data_revision, markup_revision, minijinja_value, hash)`.
type ParentListContext = (u64, u64, minijinja::Value, u64);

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
    /// Cached client default stylesheet for this plugin.
    default_sheet: Rc<Stylesheet>,
    /// Cached plugin stylesheet parsed once per view.
    plugin_sheet: Option<Rc<Stylesheet>>,
    /// Whether this view renders a user document via an official bundled
    /// document-type or preview plugin (Journal, Slides, Canvas, etc.), cached
    /// once instead of scanning installed plugins on every `<refmd-markdown>`.
    official_document_view: bool,
    /// Whether this plugin is an official bundled plugin (used for N20 host
    /// attribution banners on third-party dialogs and fullscreen views).
    is_official: bool,
    /// Localized display name of the plugin for host attribution chrome.
    plugin_display_name: String,
    /// Cross-frame memoized style resolution for this view.
    style_memo: RefCell<StyleMemo>,
    /// Structural index rebuilt once per `markup_revision`.
    structural_index: helpers::StructuralIndex,
    /// Structural overlay populated by rendered `<refmd-list>` rows.
    row_overlay: RowIndexOverlay,
    markup: Vec<Node>,
    /// Incremented whenever `self.markup` changes (full answer or partial
    /// update) so `sync_fields`, `structural_index`, and `tick` skip full-tree
    /// scans on idle frames.
    markup_revision: u64,
    synced_markup_revision: u64,
    /// Cached parent context map for `<refmd-list>` row templates.
    parent_list_ctx: RefCell<ParentListContext>,
    /// Field, markdown, and details IDs owned by rendered `<refmd-list>` rows,
    /// keyed by `(list_id, item_key)` so removed rows clean up cleanly.
    row_owned_fields: HashMap<(String, String), HashSet<String>>,
    row_owned_markdowns: HashMap<(String, String), HashSet<String>>,
    row_owned_details: HashMap<(String, String), HashSet<String>>,
    /// The data of the last whole view, which `refmd-list` draws its items
    /// from.
    data: Value,
    /// Monotonic counter incremented whenever `self.data` is replaced by a
    /// plugin answer (used by `PluginCanvas` to avoid reverting local edits
    /// against stale data while an async event is in flight).
    pub(super) data_revision: u64,
    /// A tab's title and the pane header's buttons, from the answer (parsed
    /// and sanitized once in `answer()`, never per frame).
    title: Option<String>,
    actions: Vec<(String, String, Option<super::icon::PluginIcon>)>,
    fields: HashMap<String, Field>,
    /// Trailing 100 ms debounce timers for `data-events="input"` fields.
    input_debounce: HashMap<String, (String, Task<()>)>,
    /// The states the client keeps by identifier: checkboxes/radios, selects,
    /// open `details`, one-shot visible/timer guards, focus, and scrolling.
    checked: HashMap<String, ControlState<bool>>,
    selects: HashMap<String, ControlState<String>>,
    details_open: HashMap<String, ControlState<bool>>,
    fired_visible: HashSet<String>,
    fired_timers: HashSet<String>,
    focus: RefCell<HashMap<String, FocusHandle>>,
    scrolls: RefCell<HashMap<String, ScrollHandle>>,
    list_stores: RefCell<HashMap<String, ListStore>>,
    /// Click-opened floating popover: `(popover_id, trigger_key, fallback_bounds)`.
    open_popover: Option<(String, String, Bounds<Pixels>)>,
    /// Hover-opened floating popover: `(popover_id, trigger_key, fallback_bounds)`.
    hovered_popover: Option<(String, String, Bounds<Pixels>)>,
    /// Focus-opened floating popover (`data-hover` while focus is inside trigger).
    focus_popover: Option<(String, String, Bounds<Pixels>)>,
    /// Trigger key whose focus-opened popover was explicitly dismissed by Escape.
    dismissed_focus_popover: Option<String>,
    /// Recorded trigger bounds for `popovertarget` and `data-hover` elements.
    trigger_bounds: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    /// Focus handle for active popovers so Escape closes reliably.
    popover_focus: FocusHandle,
    /// Guard forbidding recursive nested `<refmd-list>` inside list rows.
    in_list_row: Cell<bool>,
    /// Set during `render()` when a one-shot `wanted_scroll` DOM target matched.
    scroll_matched_this_frame: Cell<bool>,
    /// The element to focus or scroll to once drawn.
    wanted_focus: Option<String>,
    wanted_scroll: Option<String>,
    /// The bounds of the children of drop targets, by target, as last drawn.
    drop_children: Rc<RefCell<HashMap<String, Vec<Bounds<Pixels>>>>>,
    drop_bounds: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    busy: bool,
    /// Serialized session coordinator: queued events, coalesced `reopen()`,
    /// and coalesced `view.theme` updates run strictly one at a time.
    queue: VecDeque<QueuedEvent>,
    pending_reopen: bool,
    pending_theme: Option<(u64, Value)>,
    session_generation: u64,
    theme_generation: u64,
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
    markdowns: RefCell<HashMap<String, MarkdownEntry>>,
    /// Decoded attachment images belonging to `self.document`, keyed by
    /// normalized relative path (`attachments/<name>`).
    attachment_images: Arc<Mutex<HashMap<String, Arc<Image>>>>,
    /// Incremented whenever `attachment_images` updates so cached markdown
    /// views redraw images.
    attachment_generation: u64,
    /// Drawing surfaces (`refmd-canvas`), by element id.
    canvases: RefCell<HashMap<String, (Entity<super::canvas::PluginCanvas>, Subscription)>>,
    /// The field that has the focus in this frame, which matches `:focus`,
    /// and its structural path for O(1) `:focus-within` ancestor matching.
    focused_field: Option<String>,
    focused_path: Option<Vec<usize>>,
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
    spans: Vec<(std::ops::Range<usize>, HighlightStyle)>,
    clicks: Vec<(std::ops::Range<usize>, String)>,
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
        let default_sheet = sheet(&plugin, DEFAULT_STYLESHEET);
        let installed_self = host
            .installed()
            .into_iter()
            .find(|installed| installed.id == plugin);
        let plugin_sheet = installed_self
            .as_ref()
            .and_then(|installed| installed.manifest.style.as_deref())
            .map(|text| sheet(&plugin, text));
        let (official_document_view, is_official, plugin_display_name) =
            Self::compute_plugin_policy(
                installed_self.as_ref(),
                &plugin,
                place,
                document.is_some(),
            );
        let mut report: Vec<String> = templates
            .errors
            .iter()
            .map(|(name, error)| format!("the template {name} could not be read: {error}"))
            .collect();
        if let Some(sheet) = &plugin_sheet {
            report.extend(format_style_report(sheet.report()));
        }
        report.dedup();
        if !report.is_empty() {
            record_plugin_report(&plugin, report.iter().cloned());
        }
        let popover_focus = cx.focus_handle();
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
            default_sheet,
            plugin_sheet,
            official_document_view,
            is_official,
            plugin_display_name,
            style_memo: RefCell::default(),
            structural_index: helpers::StructuralIndex::default(),
            row_overlay: RowIndexOverlay::default(),
            markup: Vec::new(),
            markup_revision: 0,
            synced_markup_revision: 0,
            parent_list_ctx: RefCell::new((u64::MAX, u64::MAX, minijinja::Value::UNDEFINED, 0)),
            row_owned_fields: HashMap::new(),
            row_owned_markdowns: HashMap::new(),
            row_owned_details: HashMap::new(),
            data: Value::Null,
            data_revision: 0,
            title: None,
            actions: Vec::new(),
            fields: HashMap::new(),
            input_debounce: HashMap::new(),
            checked: HashMap::new(),
            selects: HashMap::new(),
            details_open: HashMap::new(),
            fired_visible: HashSet::new(),
            fired_timers: HashSet::new(),
            focus: RefCell::default(),
            scrolls: RefCell::default(),
            list_stores: RefCell::default(),
            open_popover: None,
            hovered_popover: None,
            focus_popover: None,
            dismissed_focus_popover: None,
            trigger_bounds: Rc::default(),
            popover_focus,
            in_list_row: Cell::new(false),
            scroll_matched_this_frame: Cell::new(false),
            wanted_focus: None,
            wanted_scroll: None,
            drop_children: Rc::default(),
            drop_bounds: Rc::default(),
            busy: false,
            queue: VecDeque::new(),
            pending_reopen: false,
            pending_theme: None,
            session_generation: 0,
            theme_generation: 0,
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
            focused_path: None,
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

    /// Clears cached decrypted image attachments (e.g. when this view switches
    /// to another document) and bumps `attachment_generation` so cached
    /// `<refmd-markdown>` views immediately drop previous-document images.
    fn clear_attachment_images(&mut self) {
        if let Ok(mut map) = self.attachment_images.lock() {
            map.clear();
        }
        self.attachment_generation = self.attachment_generation.wrapping_add(1);
    }

    /// Whether this view renders a user document through an official bundled
    /// document-type or preview plugin (e.g. Journal, Slides, Canvas), so its
    /// `<refmd-markdown>` follows the standard document link policy (C11:
    /// confirmation dialog on external links + document attachments).
    pub(crate) fn is_official_document_view(&self) -> bool {
        self.official_document_view
    }

    /// Whether this view's plugin is an official bundled RefMD plugin.
    pub fn is_official(&self) -> bool {
        self.is_official
    }

    /// Sanitized display name of this view's plugin for host attribution chrome.
    pub fn plugin_display_name(&self) -> &str {
        &self.plugin_display_name
    }

    /// Live check against `self.host.installed()` for whether this plugin is
    /// currently enabled and granted `documents:read` (so revocations and
    /// workspace switches take effect immediately without stale caching).
    fn live_can_read_documents(&self) -> bool {
        self.host.installed().into_iter().any(|info| {
            info.id == self.plugin
                && info.enabled
                && info
                    .grants
                    .allows(&refmd_plugins::capability::Capability::ReadDocuments)
        })
    }

    /// Whether `<refmd-markdown>` in this view may resolve `[[wikilink]]`s
    /// (official document/preview views, or plugins currently granted `documents:read`).
    pub(crate) fn can_resolve_wikilinks(&self) -> bool {
        self.official_document_view || self.live_can_read_documents()
    }

    /// Whether `<refmd-markdown>` in this view may render and open attachments
    /// strictly scoped to `self.document` (independent of C11 external-link
    /// origin grants).
    pub(crate) fn can_render_document_attachments(&self) -> bool {
        self.document.is_some()
            && (self.official_document_view
                || matches!(
                    self.place,
                    "document" | "preview" | "attachment" | "fullscreen"
                ))
    }

    fn compute_plugin_policy(
        installed: Option<&super::PluginInfo>,
        plugin_id: &str,
        place: &str,
        has_document: bool,
    ) -> (bool, bool, String) {
        let is_official = installed.is_some_and(|info| info.official);
        let official_document_view = (has_document || place == "pane")
            && installed.is_some_and(|info| {
                info.official
                    && (!info.manifest.contributes.document_types.is_empty()
                        || (matches!(place, "preview" | "fullscreen")
                            && !info.manifest.contributes.previews.is_empty()))
            });
        let raw_name = installed
            .map(|info| localized(&info.manifest.name))
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| plugin_id.to_owned());
        let display_name = helpers::sanitize_chrome_text(&raw_name, MAX_VIEW_ACTION_LABEL_CHARS);
        (official_document_view, is_official, display_name)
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
    /// the view it returns (section 5.12). Serialized and coalesced through
    /// the session coordinator so rapid theme switches cannot race.
    fn follow_theme(&mut self, cx: &mut Context<Self>) {
        self._theme = Some(cx.observe_global::<gpui_kit::component::Theme>(|this, cx| {
            let theme = super::view_theme(cx);
            let text = theme.to_string();
            if text == this.theme || this.markup.is_empty() {
                return;
            }
            this.theme = text;
            this.theme_generation = this.theme_generation.wrapping_add(1);
            this.pending_theme = Some((this.theme_generation, theme));
            this.pump_session(cx);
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

    /// Dynamic title returned by the plugin's view answer (section 5.1).
    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    /// Header action buttons returned by the plugin's view answer (section 5.1):
    /// `(action_id, sanitized_title, parsed_icon)`.
    pub fn actions(&self) -> &[(String, String, Option<super::icon::PluginIcon>)] {
        &self.actions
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
        // C10: Passive ambient chrome views (`header` and `status`) open
        // automatically on every viewed document; mark `self.document` as
        // `DATA_ONLY` so plugins without `documents:read` can still store/read
        // plugin data (`data.get` / `data.set`) without gaining implicit
        // plaintext `document.get` / `attachments.*` reads.
        let passive_chrome = matches!(self.place, "header" | "status");
        let doc = self.document.iter().map(|id| {
            if passive_chrome {
                format!("{}{id}", super::DATA_ONLY)
            } else {
                id.clone()
            }
        });
        doc.chain(self.workspace.iter().cloned())
            .chain(self.attachment.iter().cloned())
            .collect()
    }

    /// Shows a view of the plugin's own for another workspace.
    pub fn set_workspace(&mut self, workspace: Option<String>, cx: &mut Context<Self>) {
        if self.workspace != workspace {
            self.workspace = workspace;
            self.reset_transient_session();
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
            let document_changed = self.document != document;
            self.workspace = workspace;
            self.document = document;
            self.editable = editable;
            if document_changed {
                self.clear_attachment_images();
            }
            self.reset_transient_session();
            self.reopen(cx);
        }
    }

    /// Shows the view for another document, as a pane does when another
    /// document becomes active.
    pub fn set_document(&mut self, document: Option<String>, cx: &mut Context<Self>) {
        if self.document != document {
            self.document = document;
            self.clear_attachment_images();
            self.reset_transient_session();
            self.reopen(cx);
        }
    }

    fn reset_transient_session(&mut self) {
        self.session_generation = self.session_generation.wrapping_add(1);
        self.queue.clear();
        self.input_debounce.clear();
        self.fired_visible.clear();
        self.fired_timers.clear();
        self.open_popover = None;
        self.hovered_popover = None;
        self.focus_popover = None;
        self.dismissed_focus_popover = None;
        self.wanted_focus = None;
        self.wanted_scroll = None;
        self.title = None;
        self.actions.clear();
        self.row_overlay.clear();
    }

    /// Refreshes cached manifest templates, plugin stylesheet, and official
    /// document view flag (e.g. after a plugin reload or upgrade).
    fn refresh_manifest_assets(&mut self) {
        self.templates = templates_of(&self.host, &self.plugin);
        let installed_self = self
            .host
            .installed()
            .into_iter()
            .find(|installed| installed.id == self.plugin);
        let next_sheet = installed_self
            .as_ref()
            .and_then(|installed| installed.manifest.style.as_deref())
            .map(|text| sheet(&self.plugin, text));
        let sheet_changed = match (&self.plugin_sheet, &next_sheet) {
            (Some(a), Some(b)) => !Rc::ptr_eq(a, b),
            (None, None) => false,
            _ => true,
        };
        self.plugin_sheet = next_sheet;
        let (official_document_view, is_official, plugin_display_name) =
            Self::compute_plugin_policy(
                installed_self.as_ref(),
                &self.plugin,
                self.place,
                self.document.is_some(),
            );
        self.official_document_view = official_document_view;
        self.is_official = is_official;
        self.plugin_display_name = plugin_display_name;
        if sheet_changed {
            self.style_memo.borrow_mut().initialized = false;
            if let Some(sheet) = &self.plugin_sheet {
                self.note(format_style_report(sheet.report()));
            }
        }
    }

    /// Asks the plugin for the view again, as when its document changed.
    /// Serialized behind any in-flight event and coalesced if called repeatedly.
    pub fn reopen(&mut self, cx: &mut Context<Self>) {
        self.refresh_manifest_assets();
        self.pending_reopen = true;
        self.busy = true;
        cx.notify();
        self.pump_session(cx);
    }

    /// The markup the view shows.
    #[cfg(test)]
    pub fn markup(&self) -> &[Node] {
        &self.markup
    }

    /// Root markup plus all currently cached virtualized `<refmd-list>` row
    /// nodes, in list order, for integration tests.
    #[cfg(test)]
    pub fn all_rendered_nodes(&self) -> Vec<Node> {
        let mut out = self.markup.clone();
        let stores = self.list_stores.borrow();
        for store in stores.values() {
            for key in &store.keys {
                if let Some(row) = store.row_cache.get(key) {
                    out.extend(row.nodes.iter().cloned());
                }
            }
        }
        out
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

    /// Ensures `self.structural_index` matches `self.markup_revision`.
    pub(super) fn ensure_index(&mut self) {
        if self.structural_index.revision != self.markup_revision {
            self.structural_index =
                helpers::StructuralIndex::build(&self.markup, &self.id, self.markup_revision);
        }
    }

    pub(super) fn note(&mut self, lines: impl IntoIterator<Item = String>) {
        let mut recorded = Vec::new();
        for raw in lines {
            let line = helpers::truncate_report_line(raw, MAX_REPORT_LINE_BYTES);
            if !self.report.contains(&line) && self.report.len() < MAX_REPORT_LINES_PER_PLUGIN {
                self.report.push(line.clone());
            }
            recorded.push(line);
        }
        if !recorded.is_empty() {
            record_plugin_report(&self.plugin, recorded);
        }
    }

    /// Resolves a menu's items from either root markup or cached `<refmd-list>` rows.
    pub(super) fn menu_for(&self, id: &str) -> Option<&Vec<Option<(String, String)>>> {
        self.structural_index.menus.get(id).or_else(|| {
            self.row_overlay
                .by_row
                .values()
                .find_map(|idx| idx.menus.get(id))
        })
    }

    /// Resolves a popover element from either root markup or cached `<refmd-list>` rows.
    pub(super) fn popover_for(&self, id: &str) -> Option<&Element> {
        self.structural_index.popovers.get(id).or_else(|| {
            self.row_overlay
                .by_row
                .values()
                .find_map(|idx| idx.popovers.get(id))
        })
    }

    /// Resolves a control's accessible label from root markup or cached `<refmd-list>` rows.
    pub(super) fn label_for(&self, id: &str) -> Option<&str> {
        self.structural_index
            .labels
            .get(id)
            .or_else(|| {
                self.row_overlay
                    .by_row
                    .values()
                    .find_map(|idx| idx.labels.get(id))
            })
            .map(String::as_str)
    }

    /// Resolves an element's enclosing form from root markup or cached `<refmd-list>` rows.
    pub(super) fn form_for(&self, id: &str) -> Option<&str> {
        self.structural_index
            .forms
            .get(id)
            .or_else(|| {
                self.row_overlay
                    .by_row
                    .values()
                    .find_map(|idx| idx.forms.get(id))
            })
            .map(String::as_str)
    }

    /// Resolves an element's structural path from root markup or cached `<refmd-list>` rows.
    pub(super) fn id_path_for(&self, id: &str) -> Option<Vec<usize>> {
        self.structural_index
            .id_paths
            .get(id)
            .or_else(|| {
                self.row_overlay
                    .by_row
                    .values()
                    .find_map(|idx| idx.id_paths.get(id))
            })
            .cloned()
    }

    /// Resolves radio group peer IDs from root markup and cached `<refmd-list>` rows.
    pub(super) fn radio_group_for(&self, group: &str) -> Vec<String> {
        let mut out = self
            .structural_index
            .radio_groups
            .get(group)
            .cloned()
            .unwrap_or_default();
        for idx in self.row_overlay.by_row.values() {
            if let Some(extra) = idx.radio_groups.get(group) {
                for id in extra {
                    if !out.contains(id) {
                        out.push(id.clone());
                    }
                }
            }
        }
        out
    }

    /// Whether `id` declared `data-events="input"` in root markup or a cached list row.
    pub(super) fn has_input_event(&self, id: &str) -> bool {
        self.structural_index.input_event_ids.contains(id)
            || self
                .row_overlay
                .by_row
                .values()
                .any(|idx| idx.input_event_ids.contains(id))
    }

    /// Returns the cached pre-serialized parent context for `<refmd-list>` row
    /// templates, stripping each `<refmd-list>` `items` dot-path (preserving
    /// sibling keys on nested objects) so large collections are never cloned or
    /// re-serialized per row.
    pub(super) fn parent_list_context(&self) -> (minijinja::Value, u64) {
        {
            let cached = self.parent_list_ctx.borrow();
            if cached.0 == self.data_revision && cached.1 == self.markup_revision {
                return (cached.2.clone(), cached.3);
            }
        }
        let mut map = match &self.data {
            Value::Object(obj) => {
                let single_roots: HashSet<&str> = self
                    .structural_index
                    .list_specs
                    .iter()
                    .filter(|s| !s.items_path.contains('.'))
                    .map(|s| s.items_path.as_str())
                    .collect();
                let mut m = serde_json::Map::with_capacity(obj.len());
                for (k, v) in obj {
                    if !single_roots.contains(k.as_str()) {
                        m.insert(k.clone(), v.clone());
                    }
                }
                m
            }
            _ => serde_json::Map::new(),
        };
        for spec in &self.structural_index.list_specs {
            if spec.items_path.contains('.') {
                helpers::remove_dot_path(&mut map, &spec.items_path);
            }
        }
        let hash = helpers::hash_json_map(&map);
        let mj_value = minijinja::Value::from(minijinja::value::Serde(&map));
        *self.parent_list_ctx.borrow_mut() = (
            self.data_revision,
            self.markup_revision,
            mj_value.clone(),
            hash,
        );
        (mj_value, hash)
    }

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

    /// Renders an active click-opened or hover/focus-opened floating `popover`
    /// above the view beside its trigger via GPUI `deferred(anchored(...))`,
    /// strictly clamped in size and stripped of CSS positioning so untrusted
    /// plugins cannot spoof or occlude host window chrome (C10 / N20).
    fn render_active_popover(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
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
        let children = self.flow_as_with(
            &element.children,
            &mut steps,
            &mut path,
            font,
            false,
            flex,
            None,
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

mod controls;
mod render;
mod state;

#[path = "view_helpers.rs"]
mod helpers;
pub(crate) use helpers::sanitize_chrome_text;

impl Render for PluginView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_index();
        self.sync_fields(window, cx);
        self.tick(cx);
        // Dismiss any active popover whose element disappeared after an update.
        if let Some((id, _, _)) = &self.open_popover
            && self.popover_for(id).is_none()
        {
            self.open_popover = None;
        }
        if let Some((id, _, _)) = &self.hovered_popover
            && self.popover_for(id).is_none()
        {
            self.hovered_popover = None;
        }
        // Fulfill `scroll` updates targeting a `<refmd-list>` item key or list id
        // immediately before rendering; DOM element scroll targets are resolved
        // via a one-shot prepaint bounds hook in `boxed_with`.
        self.resolve_immediate_scroll();
        self.focused_field = self
            .fields
            .iter()
            .find(|(_, field)| field.state.focused(window, cx))
            .map(|(id, _)| id.clone());
        self.focused_path = self
            .focused_field
            .as_deref()
            .and_then(|id| self.id_path_for(id));
        self.prepare_frame_styles(cx);
        let fills = matches!(
            self.place,
            "document" | "tab" | "sidebar" | "left" | "preview" | "fullscreen" | "attachment"
        );
        let inline_place = matches!(self.place, "status" | "widget" | "inline");
        let has_virtual_list = self.structural_index.has_virtual_list;
        let root_scroll = (fills && !has_virtual_list).then_some(&self.scroll);
        self.scroll_matched_this_frame.set(false);
        let size = self.size.clone();
        let resize_view = cx.entity().downgrade();
        let mut steps = Vec::with_capacity(16);
        let mut path = Vec::with_capacity(16);
        let children = self.flow_with(
            &self.markup,
            &mut steps,
            &mut path,
            BASE_FONT,
            false,
            root_scroll,
            cx,
        );
        // If `wanted_scroll` targeted a DOM element that was hidden/collapsed
        // during this frame, clear it so it doesn't jump unexpectedly later.
        if self.wanted_scroll.is_some() && !self.scroll_matched_this_frame.get() {
            self.wanted_scroll = None;
        }
        // Update focus-driven `data-hover` popover (`docs/plugins.md`, 5.7).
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
                self.row_overlay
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
        let popover = self.render_active_popover(cx);
        let has_any_popover = self.open_popover.is_some()
            || self.hovered_popover.is_some()
            || self.focus_popover.is_some();
        let (uses_vp, media_bps, cur_bucket) = {
            let memo = self.style_memo.borrow();
            (
                memo.uses_viewport_units,
                memo.media_breakpoints.clone(),
                memo.breakpoint_bucket,
            )
        };
        div()
            .id(self.id.clone())
            .test_support()
            .when(!inline_place, |this| this.w_full())
            .when(fills && !has_virtual_list, |this| {
                this.size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
            })
            .when(fills && has_virtual_list, |this| {
                this.size_full().flex().flex_col().overflow_hidden()
            })
            .when(has_any_popover, |this| {
                this.on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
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
                }))
            })
            .text_size(px(BASE_FONT * f32::from(cx.theme().font_size) / 16.))
            .child(
                canvas(
                    move |bounds, _, cx| {
                        let next = (f32::from(bounds.size.width), f32::from(bounds.size.height));
                        let prev = size.get();
                        if next.0 <= 0. || next.1 <= 0. {
                            return;
                        }
                        let width_changed = (next.0 - prev.0).abs() >= 1.;
                        let height_changed = (next.1 - prev.1).abs() >= 1.;
                        if !width_changed && !height_changed {
                            return;
                        }
                        // On auto-height non-`fills` views, keep height stable
                        // to avoid content-driven `vh` feedback collapse loops.
                        let stored = if fills { next } else { (next.0, prev.1) };
                        size.set(stored);
                        let next_bucket = (
                            media_bps.partition_point(|&bp| bp <= stored.0),
                            media_bps.partition_point(|&bp| bp < stored.0),
                        );
                        let style_affected = (uses_vp
                            && (width_changed || (fills && height_changed)))
                            || (width_changed && next_bucket != cur_bucket);
                        if style_affected {
                            let view = resize_view.clone();
                            cx.defer(move |cx| {
                                let _ = view.update(cx, |_, cx| cx.notify());
                            });
                        }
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
                    .when(fills && !has_virtual_list, |this| this.min_h_full())
                    .when(fills && has_virtual_list, |this| {
                        this.flex_1().min_h_0().flex().flex_col()
                    })
                    .children(children),
            )
            .when_some(popover, |this, popover| this.child(popover))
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
