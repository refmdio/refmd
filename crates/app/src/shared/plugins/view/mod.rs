//! Plugin views: a plugin answers with data and
//! a template's name; the client fills the template (`template.rs`), reads
//! the markup (`markup.rs`), styles it with the client's default
//! stylesheet, the plugin's stylesheet, `style` attributes, and the theme,
//! and draws it here with its own components. What the user does is sent as
//! `view.event`; the plugin answers with a whole view or with updates, and
//! what the user did with elements that keep their identifiers stays.

mod audio;
mod caches;
mod controls;
mod lifecycle;
mod nvim;
mod popover;
mod render;
mod state;
mod types;
mod virtual_list;

#[path = "../view_helpers.rs"]
mod helpers;

#[cfg(test)]
mod tests;

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::hash::Hasher as _;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::label::Label;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Value;

use super::Host;
pub use super::localized;
use super::markup::{Element, Node};
use super::template::Templates;
use crate::shared::theme_style::{PartStyle, States, Stylesheet};
use crate::shared::theme_values::{Display as CssDisplay, Length};
pub use audio::{MAX_AUDIO_ATTACHMENT_BYTES, is_audio_attachment_path};
pub use caches::svg_size;
use caches::{cached_inline_svg, hash_of, inline_style, marks_regex};
pub(crate) use caches::{
    clear_caches, clear_plugin_report, plugin_report, record_plugin_report,
    resolve_inline_class_colors,
};
pub(crate) use helpers::sanitize_chrome_text;
use render::{FlowOpts, RenderCtx};
use types::{
    ControlState, Dragged, Field, FieldState, InteractiveStyles, MarkdownEntry, QueuedEvent,
    SpanCollector, Step, StyleMemo,
};
pub use types::{PaneViewSpec, PluginViewEvent};
use virtual_list::{CachedListRow, ListStore, VirtualLists};

/// The width diagrams and images are drawn for.
pub const RENDER_WIDTH: u32 = 720;

/// The most elements a view draws; longer lists are `refmd-list`.
const MAX_ELEMENTS: usize = 50_000;

/// The client's default stylesheet for the elements of plugin views
/// (section 5.6), written with the theme's variables.
pub const DEFAULT_STYLESHEET: &str = include_str!("../default.css");

/// The size of text in plugin views, before their stylesheets.
const BASE_FONT: f32 = 14.;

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

static NEXT_INSTANCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub(super) type PresenceDepartHook = Rc<RefCell<Option<Box<dyn FnMut()>>>>;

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
    /// Active UI language when the view was last opened; triggers a reopen on change.
    language: crate::i18n::Language,
    templates: Rc<Templates>,
    /// Cached client default stylesheet for this plugin.
    default_sheet: Rc<Stylesheet>,
    /// Cached plugin stylesheet parsed once per view.
    plugin_sheet: Option<Rc<Stylesheet>>,
    /// Localized display name of the plugin for host attribution chrome.
    plugin_display_name: String,
    /// Cross-frame memoized style resolution for this view.
    style_memo: RefCell<StyleMemo>,
    /// Structural index rebuilt once per `markup_revision`.
    structural_index: helpers::StructuralIndex,
    /// Isolated state for `<refmd-list>` virtualized lists.
    vlists: VirtualLists,
    markup: Vec<Node>,
    /// Incremented whenever `self.markup` changes (full answer or partial
    /// update) so `sync_fields`, `structural_index`, and `tick` skip full-tree
    /// scans on idle frames.
    markup_revision: u64,
    synced_markup_revision: u64,
    /// The data of the last whole view, which `refmd-list` draws its items
    /// from.
    data: Value,
    /// Monotonic counter incremented whenever `self.data` is replaced by a
    /// plugin answer (used by `PluginCanvas` to avoid reverting local edits
    /// against stale data while an async event is in flight).
    data_revision: u64,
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
    /// Whether a `pointerdown` started inside this view and has not yet ended.
    pointer_active: bool,
    /// Last `(width, height)` reported to elements declaring `data-events="resize"`.
    reported_sizes: Rc<RefCell<HashMap<String, (i32, i32)>>>,
    /// Focus handle for active popovers so Escape closes reliably.
    popover_focus: FocusHandle,
    /// Set during `render()` when a one-shot `wanted_scroll` DOM target matched.
    scroll_matched_this_frame: Cell<bool>,
    /// Set during `render()` when the active `<textarea>` wrapper tracks `self.nvim.focus`.
    nvim_focus_tracked: Cell<bool>,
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
    /// View-scoped short-period and one-shot timers scheduled via `view.timer`,
    /// automatically cancelled when this `PluginView` drops.
    user_timers: HashMap<String, Task<()>>,
    /// Identifier of a `"timer"` event currently in flight to the plugin, used
    /// to coalesce overlapping periodic ticks.
    in_flight_timer: Option<String>,
    /// Departure callback invoked on view close or document switch after this
    /// view has broadcast non-null `view.presence`.
    presence_depart: PresenceDepartHook,
    last_presence_sent_ms: Option<i64>,
    pending_outbound_presence: Option<Option<String>>,
    presence_throttle_task: Option<Task<()>>,
    /// Active peers currently viewing this exact `(document, plugin, view)`:
    /// `peer_device_id -> (peer_display_name, state_json, received_at_ms)`.
    peer_presence: BTreeMap<String, (Option<String>, Value, i64)>,
    pending_presence_notify: bool,
    presence_ttl_task: Option<Task<()>>,
    /// Text views of `refmd-markdown` elements, by element, with the
    /// source their marks were highlighted on.
    markdowns: RefCell<HashMap<String, MarkdownEntry>>,
    /// Decoded attachment images belonging to `self.document`, keyed by
    /// normalized relative path (`attachments/<name>`).
    attachment_images: Arc<Mutex<HashMap<String, Arc<Image>>>>,
    /// Decrypted audio attachment bytes belonging to `self.document`, keyed by
    /// normalized relative path (`attachments/<name>`), capped at 64 MiB each.
    attachment_audios: Arc<Mutex<HashMap<String, Arc<[u8]>>>>,
    /// Active in-memory `<refmd-audio>` players keyed by element ID or `ElementId`.
    audio_players: RefCell<HashMap<String, audio::AudioPlayerEntry>>,
    audio_poll_task: Option<Task<()>>,
    /// Incremented whenever `attachment_images` updates so cached markdown
    /// views redraw images.
    attachment_generation: u64,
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
    /// Embedded Neovim modal-editing coordinator for `<textarea>` controls.
    nvim: nvim::PluginNvimState,
    /// Shared block renderer (e.g. `math` plugin) for `<refmd-markdown>` math.
    block_renderer: Option<Arc<dyn crate::shared::preview::BlockRenderer>>,
    math_pending: Arc<std::sync::atomic::AtomicBool>,
    _math_watch: Option<Task<()>>,
}

impl EventEmitter<PluginViewEvent> for PluginView {}

impl PluginView {
    /// Attaches the shared block renderer (e.g. `math` plugin) so
    /// `<refmd-markdown>` renders inline `$math$` and `$$...$$` display math.
    pub fn set_block_renderer(
        &mut self,
        renderer: Option<Arc<dyn crate::shared::preview::BlockRenderer>>,
        cx: &mut Context<Self>,
    ) {
        self.block_renderer = renderer;
        self._math_watch = None;
        cx.notify();
    }

    fn schedule_math_poll_if_needed(&mut self, cx: &mut Context<Self>) {
        if self
            .math_pending
            .swap(false, std::sync::atomic::Ordering::Relaxed)
            && self._math_watch.is_none()
            && let Some(renderer) = self.block_renderer.clone()
        {
            let before = renderer.generation();
            self._math_watch = Some(cx.spawn(async move |this, cx| {
                let mut attempts = 0u8;
                loop {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(60))
                        .await;
                    attempts = attempts.saturating_add(1);
                    if renderer.generation() != before || !renderer.busy() || attempts >= 80 {
                        let _ = this.update(cx, |this, cx| {
                            this._math_watch = None;
                            cx.notify();
                        });
                        return;
                    }
                }
            }));
        }
    }

    /// Ensures `self.structural_index` matches `self.markup_revision`.
    fn ensure_index(&mut self) {
        if self.structural_index.revision != self.markup_revision {
            self.structural_index =
                helpers::StructuralIndex::build(&self.markup, &self.id, self.markup_revision);
        }
    }

    fn note(&mut self, lines: impl IntoIterator<Item = String>) {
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
    fn menu_for(&self, id: &str) -> Option<&Vec<Option<(String, String)>>> {
        self.structural_index.menus.get(id).or_else(|| {
            self.vlists
                .row_overlay
                .by_row
                .values()
                .find_map(|idx| idx.menus.get(id))
        })
    }

    /// Resolves a popover element from either root markup or cached `<refmd-list>` rows.
    fn popover_for(&self, id: &str) -> Option<&Element> {
        self.structural_index.popovers.get(id).or_else(|| {
            self.vlists
                .row_overlay
                .by_row
                .values()
                .find_map(|idx| idx.popovers.get(id))
        })
    }

    /// Resolves a control's accessible label from root markup or cached `<refmd-list>` rows.
    fn label_for(&self, id: &str) -> Option<&str> {
        self.structural_index
            .labels
            .get(id)
            .or_else(|| {
                self.vlists
                    .row_overlay
                    .by_row
                    .values()
                    .find_map(|idx| idx.labels.get(id))
            })
            .map(String::as_str)
    }

    /// Resolves an element's enclosing form from root markup or cached `<refmd-list>` rows.
    fn form_for(&self, id: &str) -> Option<&str> {
        self.structural_index
            .forms
            .get(id)
            .or_else(|| {
                self.vlists
                    .row_overlay
                    .by_row
                    .values()
                    .find_map(|idx| idx.forms.get(id))
            })
            .map(String::as_str)
    }

    /// Resolves an element's structural path from root markup or cached `<refmd-list>` rows.
    fn id_path_for(&self, id: &str) -> Option<Vec<usize>> {
        self.structural_index
            .id_paths
            .get(id)
            .or_else(|| {
                self.vlists
                    .row_overlay
                    .by_row
                    .values()
                    .find_map(|idx| idx.id_paths.get(id))
            })
            .cloned()
    }

    /// Resolves radio group peer IDs from root markup and cached `<refmd-list>` rows.
    fn radio_group_for(&self, group: &str) -> Vec<String> {
        let mut out = self
            .structural_index
            .radio_groups
            .get(group)
            .cloned()
            .unwrap_or_default();
        for idx in self.vlists.row_overlay.by_row.values() {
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
    fn has_input_event(&self, id: &str) -> bool {
        self.structural_index.input_event_ids.contains(id)
            || self
                .vlists
                .row_overlay
                .by_row
                .values()
                .any(|idx| idx.input_event_ids.contains(id))
    }

    /// Whether the single top-level root element of `self.markup` explicitly
    /// declares `overflow: hidden` / `overflow-y: hidden` in CSS, indicating
    /// that the view manages its own viewport layout (such as a full-screen
    /// stage or split virtual-list container).
    fn root_declares_overflow_hidden(&self, cx: &App) -> bool {
        let mut elems = self.markup.iter().filter_map(|node| match node {
            Node::Element(el) => Some(el),
            Node::Text(_) => None,
        });
        let Some(root) = elems.next() else {
            return false;
        };
        if elems.next().is_some() {
            return false;
        }
        let step = Step {
            tag: root.tag.clone(),
            states: States::default(),
            attributes: root.attributes.clone(),
        };
        let style = self.style_of(&[step], BASE_FONT, cx);
        matches!(
            style.overflow_y,
            Some(crate::shared::theme_values::Overflow::Hidden)
        )
    }

    /// Returns the cached pre-serialized parent context for `<refmd-list>` row
    /// templates, stripping each `<refmd-list>` `items` dot-path (preserving
    /// sibling keys on nested objects) so large collections are never cloned or
    /// re-serialized per row.
    fn parent_list_context(&self) -> (minijinja::Value, u64) {
        {
            let cached = self.vlists.parent_ctx.borrow();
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
        *self.vlists.parent_ctx.borrow_mut() = (
            self.data_revision,
            self.markup_revision,
            mj_value.clone(),
            hash,
        );
        (mj_value, hash)
    }
}

impl Render for PluginView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let language = crate::i18n::current();
        if self.language != language {
            self.language = language;
            let installed_self = self
                .host
                .installed()
                .into_iter()
                .find(|installed| installed.id == self.plugin);
            self.plugin_display_name =
                Self::compute_plugin_display_name(installed_self.as_ref(), &self.plugin);
            self.reopen(cx);
        }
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
            .map(|(id, _)| id.clone())
            .or_else(|| {
                self.nvim
                    .focus
                    .is_focused(window)
                    .then(|| self.nvim.active_field.clone())
                    .flatten()
            });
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
        let root_locks_scroll = fills && self.root_declares_overflow_hidden(cx);
        let root_scroll = (fills && !root_locks_scroll).then_some(&self.scroll);
        self.scroll_matched_this_frame.set(false);
        self.nvim_focus_tracked.set(false);
        let size = self.size.clone();
        let resize_view = cx.entity().downgrade();
        let mut steps = Vec::with_capacity(16);
        let mut path = Vec::with_capacity(16);
        let mut rctx = RenderCtx::new(&mut steps, &mut path, BASE_FONT, false, root_scroll);
        let children = self.flow_in(&self.markup, FlowOpts::default(), &mut rctx, cx);
        // If `wanted_scroll` targeted a DOM element that was hidden/collapsed
        // during this frame, clear it so it doesn't jump unexpectedly later.
        if self.wanted_scroll.is_some() && !self.scroll_matched_this_frame.get() {
            self.wanted_scroll = None;
        }
        self.update_focus_popover(window, cx);
        self.ensure_nvim_poller(window, cx);
        if self.block_renderer.is_some() && self._math_watch.is_none() {
            cx.defer_in(window, |this, _, cx| {
                this.schedule_math_poll_if_needed(cx);
            });
        }
        let nvim_cmdline = self.render_nvim_cmdline(cx);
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
            .when(!self.nvim_focus_tracked.get(), |this| {
                this.track_focus(&self.nvim.focus)
            })
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.handle_nvim_key(event, window, cx);
            }))
            .when(!inline_place, |this| this.w_full())
            .when(fills && !root_locks_scroll, |this| {
                this.size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
            })
            .when(fills && root_locks_scroll, |this| {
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
                    .when(fills && !root_locks_scroll, |this| this.min_h_full())
                    .when(fills && root_locks_scroll, |this| {
                        this.flex_1().min_h_0().flex().flex_col()
                    })
                    .children(children),
            )
            .when_some(nvim_cmdline, |this, bar| this.child(bar))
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
