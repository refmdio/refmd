//! Rendered editing: the document drawn block by block as it reads, with the
//! Markdown of the block being edited shown as text in place.
//!
//! The text stays Markdown. The block under the caret is an ordinary text
//! field holding that block's Markdown, so typing, selection, undo, and input
//! methods behave as in the source editor; the other blocks are drawn
//! rendered. Edits go into the document's source editor, which saves them and
//! merges changes from others, and changes from others reach the rendered
//! blocks and the block being edited without moving its caret.

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap};
use std::ops::Range;
use std::rc::Rc;

use gpui_kit::component::input::{
    Enter, IndentInline, InputEvent, InputState, OutdentInline, Paste, Redo, TextareaState, Undo,
};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::text::TextViewState;
use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::editor::{DocumentEditor, EditorEvent};
use super::lists::Key as ListKey;
use super::presence::{self, Caret};
use super::properties::PropertyType;
use super::rendered_markdown::{
    ActiveBlockStyle, LiveUnit, LiveUnitKind, active_block_style, math_block_body,
    split_live_units_with, split_source_units, unit_typography,
};
use super::text::map_offset;
use super::theme_parts::{self, Themed as _, content_chain, editor_chain, within};
use super::workbench::Hooks;
use crate::i18n::tr;

mod decorations;
mod editing;
pub(crate) mod find;
mod helpers;
mod history;
mod inline;
mod navigation;
mod nvim;
mod props;
mod render;
mod selection;
mod table;
mod table_render;
#[cfg(test)]
mod tests;
mod unit_render;

use helpers::*;

type PendingClick = Rc<Cell<Option<(usize, Point<Pixels>)>>>;
type HoveredLink = Rc<std::cell::RefCell<Option<(SharedString, Point<Pixels>)>>>;

/// Emitted after the rendered/view page scrolls, so a split view keeps the
/// paired plain-Markdown editor in step.
pub struct Scrolled;

/// How [`RenderedEditor`] presents the Markdown document.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DisplayMode {
    /// Live Preview: formatted inactive blocks, interactive Properties widget
    /// for frontmatter, and in-place active-line editing.
    #[default]
    LivePreview,
    /// Styled Source Mode: raw Markdown syntax markers stay visible on every
    /// line while keeping scaled H1–H6 heading sizes, inline formatting, muted
    /// monospace frontmatter, and code block styling.
    Source,
    /// Read-only Reading View: formatted Markdown + read-only Properties.
    Preview,
}

impl DisplayMode {
    pub fn is_source(self) -> bool {
        self == Self::Source
    }

    pub fn is_read_only(self) -> bool {
        self == Self::Preview
    }
}

/// Which inline property field is currently being edited in Live Preview.
#[derive(Clone, Debug, PartialEq, Eq)]
enum ActivePropEdit {
    Key {
        key: String,
    },
    Value {
        key: String,
        prop_type: PropertyType,
    },
    ListItem {
        key: String,
        prop_type: PropertyType,
    },
    Checkbox {
        key: String,
    },
    AddKey,
}

impl ActivePropEdit {
    fn key(&self) -> Option<&str> {
        match self {
            Self::Key { key }
            | Self::Value { key, .. }
            | Self::ListItem { key, .. }
            | Self::Checkbox { key } => Some(key.as_str()),
            Self::AddKey => None,
        }
    }
}

/// Active cell coordinates when editing a GFM table inline cell by cell.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ActiveTableCell {
    table_range: Range<usize>,
    row: usize,
    col: usize,
}

/// Which row or column Grab menu is currently open on a table.
#[derive(Clone, Debug, PartialEq, Eq)]
enum TableGrabMenu {
    Row { unit_index: usize, row: usize },
    Col { unit_index: usize, col: usize },
}

#[derive(Clone)]
struct DraggedTableCol {
    unit_index: usize,
    col: usize,
}

#[derive(Clone)]
struct DraggedTableRow {
    unit_index: usize,
    row: usize,
}

struct DragGhost;

impl Render for DragGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size(px(1.))
    }
}

#[derive(Clone, Debug)]
enum EmbedCacheEntry {
    Loading,
    Ready { lines: Vec<String> },
    Missing,
}

/// Recorded text layout segment inside a rendered unit for character-accurate
/// mouse hit-testing (Shift+Click and single/multi-line drag selection).
#[derive(Clone)]
struct TextHitSegment {
    pub layout: gpui_kit::TextLayout,
    /// Starting byte offset in `RenderedEditor::text` corresponding to byte 0 of `raw`.
    pub source_start: usize,
    /// Raw Markdown slice corresponding to this segment.
    pub raw: String,
    /// Displayed text held by `layout` (identical to `raw` in Source / CodeLine).
    pub display: String,
}

/// Recorded vertical bounds and optional text segments of one rendered row in
/// the latest painted frame.
struct UnitHitEntry {
    pub range: Range<usize>,
    pub bounds: Bounds<Pixels>,
    pub is_active: bool,
    pub segments: Vec<TextHitSegment>,
}

/// Active pointer drag-selection state.
#[derive(Clone, Copy, Debug)]
struct MouseDragSelection {
    /// Fixed selection anchor in document UTF-8 bytes.
    pub anchor: usize,
    /// Window pointer position where `MouseDown` occurred.
    pub start_pos: Point<Pixels>,
    /// True if the press started inside the active `Textarea` (`render_input`).
    pub started_in_input: bool,
    /// True once pointer movement (or Shift+Click) activated `doc_selection`.
    pub activated: bool,
}

/// Tracks an active continuous typing/deleting burst so consecutive keystrokes
/// within a short window coalesce into a single document undo step.
#[derive(Clone, Copy)]
struct UndoTypingState {
    at_ms: u64,
    caret_doc: usize,
    was_insert: bool,
}

pub struct RenderedEditor<B: Hooks> {
    backend: Rc<B>,
    editor: Entity<DocumentEditor<B>>,
    /// The document's text as last read from or written to the source
    /// editor (or updated via live `preview_text`).
    text: String,
    /// Last value observed from `self.editor`'s body, so an unchanged initial
    /// empty read doesn't overwrite a live `preview_text` update in split view.
    last_source_text: String,
    /// Line-native Live Preview units (1:1 lines including blanks, plus
    /// multi-line FrontMatter / Code / Table blocks).
    units: Vec<LiveUnit>,
    /// The bytes of `text` that `input` holds, while a unit is edited.
    active: Option<Range<usize>>,
    /// Active table cell when editing a GFM table inline without expanding to
    /// raw pipe Markdown.
    active_table: Option<ActiveTableCell>,
    /// Open Grab menu on a table row/column handle.
    table_menu: Option<TableGrabMenu>,
    /// Per-callout fold state keyed by opening byte offset.
    callout_collapsed: HashMap<usize, bool>,
    /// Folded heading / parent list item byte offsets.
    folded_starts: std::collections::HashSet<usize>,
    /// Cached embedded-note excerpts keyed by raw embed spec (`target#heading`).
    embed_cache: HashMap<String, EmbedCacheEntry>,
    input: Entity<TextareaState>,
    /// The client's rendering of blocks, by their Markdown.
    views: HashMap<String, AnyView>,
    /// Relative attachment paths (`attachments/<name>`) mapped to their
    /// encrypted attachment identifiers for the current document.
    attachments: std::collections::BTreeMap<String, super::model::ItemId>,
    carets: Vec<Caret>,
    /// A change from others arrived while text was being composed.
    remote_waiting: bool,
    /// The interface's language its placeholder is worded in.
    language: Option<crate::i18n::Language>,
    /// The block edited last, which Enter edits again.
    last_block: usize,
    /// Remembered horizontal character column while stepping across lines
    /// (including empty lines) with Up/Down.
    preferred_col: Option<usize>,
    /// Cross-line / mouse document selection `(anchor_byte, head_byte)`.
    doc_selection: Option<(usize, usize)>,
    /// Active pointer drag-selection state (supports both intra-line and
    /// cross-line drags, including promotion from the active `Textarea`).
    mouse_drag: Option<MouseDragSelection>,
    /// Last document byte offset clicked by the user (fallback anchor for
    /// Shift+Click in Preview mode or when no block is currently active).
    last_click_offset: Option<usize>,
    /// Latest window pointer position while dragging a selection (used by the
    /// edge auto-scroll timer to keep extending `doc_selection`).
    last_drag_pos: Option<Point<Pixels>>,
    /// Shared auto-scroll delta (px per ~16ms tick; positive = down, negative = up).
    drag_scroll_delta: std::sync::Arc<std::sync::Mutex<Option<Pixels>>>,
    /// Running background timer task for drag edge auto-scrolling.
    _drag_scroll_task: Option<Task<()>>,
    /// Set when a pointer drag or Shift+Click updated `doc_selection`, so the
    /// trailing `on_click` on release does not collapse the selection.
    drag_selected: bool,
    /// When true, the next paint of the unit containing `doc_selection`'s head
    /// scrolls the viewport so keyboard selection extension stays visible.
    scroll_to_selection_head: Rc<Cell<bool>>,
    /// Painted per-frame hit-test geometry for every visible unit.
    unit_hits: Rc<std::cell::RefCell<Vec<UnitHitEntry>>>,
    /// Temporary collector populated while building a single unit's text segments.
    current_unit_segments: Rc<std::cell::RefCell<Vec<TextHitSegment>>>,
    /// Painted bounds of the document body container (excluding title / properties).
    body_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// Set during render when an inline `$...$` expression is waiting for the
    /// math block renderer to finish producing its SVG.
    inline_math_pending: Rc<Cell<bool>>,
    /// Active watcher waiting for the math renderer generation to advance.
    _inline_math_watch: Option<Task<()>>,
    /// Window click coordinates waiting for the newly mounted active line's
    /// `Textarea` layout so the caret lands on the exact clicked character.
    pending_click: PendingClick,
    /// Last link `(url, pointer)` hovered inside an `InteractiveText`, persisted
    /// across repaints so re-entering the same character after closing a preview
    /// card with Escape still triggers `notify_document_hover`.
    hovered_link_url: HoveredLink,
    /// Link URL pressed on `MouseDown` inside a rendered inline span so that
    /// same-frame fast clicks activate the link before the parent block's
    /// `on_click` can steal focus into edit mode.
    pending_link_click: Rc<std::cell::RefCell<Option<String>>>,
    /// Lowercased document title -> `ItemId` map for the current workspace so
    /// hovering `[[Title]]` wikilinks resolves synchronously for page previews.
    workspace_docs: Rc<std::cell::RefCell<HashMap<String, super::model::ItemId>>>,
    /// Document-level undo/redo stacks `(text, caret_byte)` so undo survives
    /// Enter, line switches, and table edits across the shared `TextareaState`.
    undo_stack: Vec<(String, usize)>,
    redo_stack: Vec<(String, usize)>,
    last_undo_typing: Option<UndoTypingState>,
    /// When true, the next paint of the active line scrolls the viewport so
    /// the caret stays visible.
    scroll_to_caret: Rc<Cell<bool>>,
    /// In-document Find & Replace bar state (`Ctrl/Cmd+F`, `Ctrl/Cmd+H`).
    find: Option<find::FindState>,
    /// When true, the next paint of the unit containing the active find match
    /// scrolls it into view without stealing focus from the Find input.
    scroll_to_find_match: Rc<Cell<bool>>,
    /// The block a document dragged over the editor is over.
    drag_block: Option<usize>,
    /// Cached syntax-highlighted spans for fenced code blocks keyed by
    /// `(document text, dark mode, highlight theme name)` so `render()` avoids
    /// re-running `syntect` on every frame.
    #[allow(clippy::type_complexity)]
    code_highlights_cache: Option<(String, bool, SharedString, Rc<CodeBlockHighlights>)>,
    /// The ranges comments are on, in characters of the document, and
    /// plugins' decorations of the block being edited.
    marks: Vec<super::comments::Mark>,
    plugin_marks: Vec<gpui_kit::component::input::TextDecoration>,
    /// Evaluated plugin inline part renders for `inline_text` (docs/plugins.md 6.4).
    inline_renders: Vec<(Range<usize>, super::plugins::editor_ext::InlineRender)>,
    inline_text: String,
    inline_host: Option<(super::plugins::Host, String)>,
    inline_workbench: Option<WeakEntity<super::workbench::Workbench<B>>>,
    #[allow(clippy::type_complexity)]
    inline_views: Rc<std::cell::RefCell<HashMap<String, Entity<super::plugins::view::PluginView>>>>,
    /// Others' carets in the block being edited, drawn as bars.
    caret_marks: Vec<presence::CaretMark>,
    /// The text of each rendered block as its Markdown view holds it, so
    /// that comments are marked in it.
    block_texts: HashMap<usize, BlockText>,
    /// When true, renders the document with identical layout and typography as
    /// Live Preview without allowing inline edits (Reading / View mode).
    read_only: bool,
    /// Presentation mode: Live Preview, styled Source Mode, or Preview.
    display_mode: DisplayMode,
    /// Whether absolute line numbers are shown in the gutter (Source split view).
    show_line_numbers: bool,
    /// Single-line input shared by inline Properties editing in Live Preview.
    props_input: Entity<InputState>,
    /// Whether the Properties card is currently collapsed.
    props_collapsed: bool,
    /// Per-key property type overrides chosen from the Properties type menu.
    props_types: BTreeMap<String, PropertyType>,
    /// Active inline property edit target, if any.
    props_edit: Option<ActivePropEdit>,
    /// Key whose Properties type/rename/delete menu is open, if any.
    props_menu: Option<String>,
    scroll: ScrollHandle,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

/// Block-level syntax highlight cache entry keyed by opening-fence byte offset:
/// `(body_start_byte, block_relative_spans)`.
type CodeBlockHighlights = HashMap<usize, (usize, Vec<(Range<usize>, gpui_kit::HighlightStyle)>)>;

/// A rendered block's text, as its Markdown view holds it.
struct BlockText {
    generation: u64,
    source: String,
    state: Entity<TextViewState>,
    /// The comment marks placed on it, in characters of the block.
    marked: Option<Vec<(Range<usize>, bool)>>,
}

/// How a range a comment is on is drawn in text being edited: a background
/// and an underline in the `warning` token, stronger for the thread the
/// reader is on.
pub fn comment_mark(warning: Hsla, active: bool) -> gpui_kit::HighlightStyle {
    gpui_kit::HighlightStyle {
        background_color: Some(warning.opacity(if active { 0.4 } else { 0.18 })),
        underline: Some(gpui_kit::UnderlineStyle {
            thickness: px(1.),
            color: Some(warning),
            wavy: false,
        }),
        ..Default::default()
    }
}

impl<B: Hooks> RenderedEditor<B> {
    /// The byte offset of the active block's caret in the document's Markdown text.
    pub fn caret_offset(&self, cx: &App) -> Option<usize> {
        self.active
            .as_ref()
            .map(|active| active.start + self.input.read(cx).cursor().min(active.len()))
    }

    pub fn new(
        backend: Rc<B>,
        editor: Entity<DocumentEditor<B>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let body = editor.read(cx).body().clone();
        let text = body.read(cx).value().to_string();
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .soft_wrap(true)
                .auto_grow(1, 4000)
        });
        let props_input = cx.new(|cx| InputState::new(window, cx));
        let focus = cx.focus_handle();
        let input_focus = input.focus_handle(cx);
        let weak = cx.weak_entity();
        editor.update(cx, |editor, _| {
            editor.set_nvim_external_focus(Some((focus.clone(), input_focus)));
            editor.set_nvim_external_display_motion(Some(Rc::new(move |req, anchor, cx| {
                let view = weak.upgrade()?;
                view.read(cx).resolve_nvim_display_motion(req, anchor, cx)
            })));
        });
        let subscriptions = vec![
            cx.subscribe_in(&input, window, |this, _, event, window, cx| {
                if let InputEvent::Change = event {
                    this.input_changed(window, cx);
                    if this.remote_waiting && !this.input.read(cx).is_composing() {
                        this.sync_from_source(window, cx);
                    }
                }
            }),
            cx.subscribe_in(&props_input, window, |this, _, event, window, cx| {
                if let InputEvent::Blur = event
                    && this.props_edit.is_some()
                {
                    this.commit_prop_edit(false, window, cx);
                }
            }),
            cx.observe_in(&body, window, |this, _, window, cx| {
                this.sync_from_source(window, cx)
            }),
            cx.subscribe_in(
                &editor,
                window,
                |this, _, event: &EditorEvent, window, cx| match event {
                    EditorEvent::NvimStateChanged => this.sync_nvim_state(window, cx),
                    EditorEvent::NvimEditorAction(action) => {
                        this.apply_nvim_editor_action(*action, window, cx);
                    }
                    _ => {}
                },
            ),
            // The caret moves without changing the text.
            cx.observe(&input, |_, _, cx| cx.notify()),
        ];
        let units = split_live_units_with(&text, B::renders_block);
        let mut editor_view = Self {
            backend,
            editor,
            last_source_text: text.clone(),
            text,
            units,
            active: None,
            active_table: None,
            table_menu: None,
            callout_collapsed: HashMap::new(),
            folded_starts: std::collections::HashSet::new(),
            embed_cache: HashMap::new(),
            input,
            views: HashMap::new(),
            attachments: std::collections::BTreeMap::new(),
            carets: Vec::new(),
            remote_waiting: false,
            language: None,
            last_block: 0,
            preferred_col: None,
            doc_selection: None,
            mouse_drag: None,
            last_click_offset: None,
            last_drag_pos: None,
            drag_scroll_delta: std::sync::Arc::new(std::sync::Mutex::new(None)),
            _drag_scroll_task: None,
            drag_selected: false,
            scroll_to_selection_head: Rc::new(Cell::new(false)),
            unit_hits: Rc::new(std::cell::RefCell::new(Vec::new())),
            current_unit_segments: Rc::new(std::cell::RefCell::new(Vec::new())),
            body_bounds: Rc::new(Cell::new(None)),
            inline_math_pending: Rc::new(Cell::new(false)),
            _inline_math_watch: None,
            pending_click: Rc::new(Cell::new(None)),
            hovered_link_url: Rc::new(std::cell::RefCell::new(None)),
            pending_link_click: Rc::new(std::cell::RefCell::new(None)),
            workspace_docs: Rc::new(std::cell::RefCell::new(HashMap::new())),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            last_undo_typing: None,
            scroll_to_caret: Rc::new(Cell::new(false)),
            find: None,
            scroll_to_find_match: Rc::new(Cell::new(false)),
            drag_block: None,
            code_highlights_cache: None,
            marks: Vec::new(),
            plugin_marks: Vec::new(),
            inline_renders: Vec::new(),
            inline_text: String::new(),
            inline_host: None,
            inline_workbench: None,
            inline_views: Rc::new(std::cell::RefCell::new(HashMap::new())),
            caret_marks: Vec::new(),
            block_texts: HashMap::new(),
            read_only: false,
            display_mode: DisplayMode::LivePreview,
            show_line_numbers: false,
            props_input,
            props_collapsed: false,
            props_types: BTreeMap::new(),
            props_edit: None,
            props_menu: None,
            scroll: ScrollHandle::new(),
            focus,
            _subscriptions: subscriptions,
        };
        editor_view.refresh_attachments(window, cx);
        editor_view.refresh_workspace_docs(window, cx);
        if editor_view.text.trim().is_empty() && !editor_view.display_mode.is_source() {
            let end = editor_view.text.len();
            editor_view.active = Some(0..end);
        } else if editor_view.editor.read(cx).nvim_ready() {
            editor_view.sync_nvim_state(window, cx);
        }
        editor_view
    }

    #[cfg(any(test, feature = "perf-harness"))]
    pub fn text(&self) -> &str {
        &self.text
    }

    #[cfg(any(test, feature = "perf-harness"))]
    pub fn scroll_offset_y(&self) -> f32 {
        f32::from(self.scroll.offset().y)
    }

    #[cfg(any(test, feature = "perf-harness"))]
    pub fn scroll_by_pixels(&mut self, dy: f32, cx: &mut Context<Self>) -> bool {
        let max_y = f32::from(self.scroll.max_offset().y);
        if max_y <= 1.0 {
            return false;
        }
        let cur = f32::from(self.scroll.offset().y);
        let next = (cur - dy).clamp(-max_y, 0.0);
        if (next - cur).abs() < 0.5 {
            // Wrap back to top if we reached the bottom so repeated wheel steps always move.
            self.scroll.set_offset(point(px(0.), px(0.)));
        } else {
            self.scroll.set_offset(point(px(0.), px(next)));
        }
        cx.notify();
        true
    }

    #[cfg(any(test, feature = "perf-harness"))]
    pub fn units(&self) -> &[LiveUnit] {
        &self.units
    }

    #[cfg(test)]
    pub fn props_input_value(&self, cx: &App) -> String {
        self.props_input.read(cx).value().to_string()
    }

    /// Loads the current workspace's non-trashed document titles so hovering
    /// `[[Title]]` / `[[Title#Heading]]` wikilinks triggers page previews.
    fn refresh_workspace_docs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.editor.read(cx).workspace();
        let reply = self.backend.documents(workspace);
        let cache = self.workspace_docs.clone();
        cx.spawn_in(window, async move |_, _| {
            let Ok(docs) = reply.await else {
                return;
            };
            let mut map = cache.borrow_mut();
            map.clear();
            for doc in docs {
                if !doc.is_folder() && doc.trashed.is_none() {
                    let key = doc.title.trim().to_lowercase();
                    if !key.is_empty() {
                        map.entry(key).or_insert(doc.resource);
                    }
                }
            }
        })
        .detach();
    }

    /// Loads this document's relative attachment map (`attachments/<name>` -> id)
    /// and forwards it to all mounted preview blocks.
    fn refresh_attachments(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_attachments_inner(false, window, cx);
    }

    /// Refreshes this document's attachment map and retries any embedded images
    /// or files that previously failed/missed before their manifests synced.
    pub(crate) fn refresh_attachments_and_retry(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.refresh_attachments_inner(true, window, cx);
    }

    fn refresh_attachments_inner(
        &mut self,
        retry_existing: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if retry_existing {
            for view in self.views.values() {
                B::retry_markdown_attachments(view, cx);
            }
        }
        let (workspace, resource) = {
            let ed = self.editor.read(cx);
            (ed.workspace(), ed.resource())
        };
        let reply = self.backend.document_attachments(workspace, resource);
        cx.spawn_in(window, async move |this, cx| {
            let Ok(map) = reply.await else {
                return;
            };
            this.update(cx, |this, cx| {
                let changed = this.attachments != map;
                if changed {
                    this.attachments = map.clone();
                    for view in this.views.values() {
                        B::set_markdown_document(view, resource, cx);
                        B::set_markdown_attachments(view, map.clone(), cx);
                    }
                }
                if retry_existing {
                    for view in this.views.values() {
                        B::retry_markdown_attachments(view, cx);
                    }
                }
                if changed || retry_existing {
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn set_text_local(&mut self, text: String) {
        self.text = text;
        self.units = if self.display_mode.is_source() {
            split_source_units(&self.text)
        } else {
            split_live_units_with(&self.text, B::renders_block)
        };
        self.refresh_find_matches();
    }

    fn active_unit(&self) -> Option<&LiveUnit> {
        let active = self.active.as_ref()?;
        self.units.iter().find(|u| unit_overlaps_active(u, active))
    }

    #[cfg(test)]
    pub fn display_mode(&self) -> DisplayMode {
        self.display_mode
    }

    pub fn set_display_mode(&mut self, mode: DisplayMode, cx: &mut Context<Self>) {
        if self.display_mode == mode {
            return;
        }
        let was_source = self.display_mode.is_source();
        self.display_mode = mode;
        self.read_only = mode.is_read_only();
        if mode.is_read_only() || was_source != mode.is_source() {
            self.clear_editing(cx);
            let text = self.text.clone();
            self.set_text_local(text);
        }
        cx.notify();
    }

    pub fn set_show_line_numbers(&mut self, show: bool, cx: &mut Context<Self>) {
        if self.show_line_numbers != show {
            self.show_line_numbers = show;
            cx.notify();
        }
    }

    /// Closes any active inline block/table editor and clears transient
    /// selection/menu state (used when switching to read-only or losing edit
    /// permission).
    pub fn clear_editing(&mut self, cx: &mut Context<Self>) {
        self.active = None;
        self.active_table = None;
        self.table_menu = None;
        self.props_edit = None;
        self.props_menu = None;
        self.doc_selection = None;
        self.finish_mouse_drag();
        self.last_undo_typing = None;
        self.pending_click.set(None);
        cx.notify();
    }

    /// Drops cached transcluded note bodies so edits to embedded documents
    /// show up without reopening the tab.
    pub fn invalidate_embeds(&mut self, cx: &mut Context<Self>) {
        if !self.embed_cache.is_empty() {
            self.embed_cache.clear();
            cx.notify();
        }
    }

    #[cfg(test)]
    pub fn active_table_cell(&self) -> Option<(usize, usize)> {
        self.active_table.as_ref().map(|c| (c.row, c.col))
    }

    /// Updates displayed text directly for a read-only view (e.g. the view pane
    /// of a split view following live edits in the source pane).
    pub fn preview_text(&mut self, text: String, cx: &mut Context<Self>) {
        if self.read_only && self.text != text {
            self.set_text_local(text);
            cx.notify();
        }
    }

    #[cfg(test)]
    pub fn scroll_offset(&self) -> Point<Pixels> {
        self.scroll.offset()
    }

    pub fn scroll_fraction(&self) -> Option<f32> {
        super::preview::scroll_fraction(-self.scroll.offset().y, self.scroll.max_offset().y)
    }

    pub fn set_scroll_fraction(&mut self, fraction: f32, cx: &mut Context<Self>) {
        let range = self.scroll.max_offset().y;
        if range > px(1.) {
            self.scroll
                .set_offset(point(px(0.), -range * fraction.clamp(0., 1.)));
            cx.notify();
        }
    }

    #[cfg(test)]
    pub fn image_ready(&self, id: super::model::ItemId, cx: &App) -> bool {
        self.views.values().any(|view| {
            view.clone()
                .downcast::<super::preview::Preview>()
                .is_ok_and(|preview| preview.read(cx).image_ready(id))
        })
    }

    /// The bytes of the text being edited as Markdown, if a block is.
    pub fn active_range(&self) -> Option<Range<usize>> {
        self.active.clone()
    }

    pub fn input(&self) -> &Entity<TextareaState> {
        &self.input
    }

    /// The active block's textarea when a unit is currently open for editing.
    pub fn active_input(&self) -> Option<Entity<TextareaState>> {
        self.active.is_some().then(|| self.input.clone())
    }

    /// Whether focus is in the rendered editor, its active block input, or an
    /// active inline Properties field.
    pub fn is_focused(&self, window: &Window, cx: &App) -> bool {
        self.focus.is_focused(window)
            || self.input.focus_handle(cx).is_focused(window)
            || self.props_input.focus_handle(cx).is_focused(window)
    }

    /// Whether focus is specifically in the active block's `TextareaState`.
    #[cfg(test)]
    pub fn is_input_focused(&self, window: &Window, cx: &App) -> bool {
        self.input.focus_handle(cx).is_focused(window)
    }

    /// The characters of the document selected in the block being edited,
    /// if any.
    pub fn selected_chars(&self, cx: &App) -> Option<Range<usize>> {
        if let Some((anchor, head)) = self.doc_selection {
            let from = anchor.min(head).min(self.text.len());
            let to = anchor.max(head).min(self.text.len());
            if from < to {
                return Some(super::comments::char_range(&self.text, &(from..to)));
            }
        }
        let active = self.active.as_ref()?;
        let input = self.input.read(cx);
        let selected = input.selected_range();
        if selected.is_empty() {
            return None;
        }
        let start = presence::char_offset(&self.text, active.start);
        let local = super::comments::char_range(&input.value(), &selected);
        Some(start + local.start..start + local.end)
    }
}
