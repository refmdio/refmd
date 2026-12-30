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

use crate::i18n::tr;
use crate::shared::editor::{DocumentEditor, EditorEvent};
use crate::shared::lists::Key as ListKey;
use crate::shared::presence::{self, Caret};
use crate::shared::properties::PropertyType;
use crate::shared::rendered_markdown::{
    ActiveBlockStyle, LiveUnit, LiveUnitKind, active_block_style, math_block_body,
    split_live_units_with, split_source_units, unit_typography,
};
use crate::shared::text::map_offset;
use crate::shared::theme_parts::{self, Themed as _, content_chain, editor_chain, within};
use crate::shared::workbench::Hooks;

mod decorations;
mod editing;
pub(crate) mod find;
mod helpers;
mod history;
mod inline;
mod live_tokens;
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

/// Virtualized row item rendered by `RenderedEditor`'s variable-height `List`.
#[derive(Clone, Debug)]
pub(super) enum DisplayRow {
    Header {
        doc_editable: bool,
        editable: bool,
        show_draft_props: bool,
    },
    ActiveInput {
        range: Range<usize>,
        start_line: usize,
    },
    Unit {
        unit_index: usize,
    },
    EmptyBody,
    Tail {
        editable: bool,
    },
}

/// Snapshot of document/UI versions that affect virtualized row mapping or heights.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DisplaySyncMeta {
    pub text_version: u64,
    pub ui_revision: u64,
    pub doc_editable: bool,
    pub editable: bool,
    pub is_source: bool,
    pub show_rel: bool,
    pub show_abs: bool,
    pub active_line: usize,
    pub show_draft_props: bool,
    pub active_range: Option<Range<usize>>,
    pub active_table_range: Option<Range<usize>>,
    pub props_editing: bool,
    pub find_match_unit: Option<usize>,
    pub selection_head_unit: Option<usize>,
}

/// Theme-scoped per-code-block `syntect` highlight cache so editing text outside
/// a fenced code block reuses cached highlight spans in `O(1)`.
#[derive(Default)]
pub(super) struct PerBlockHighlightCache {
    pub is_dark: bool,
    pub theme_name: SharedString,
    #[allow(clippy::type_complexity)]
    pub entries: HashMap<u64, (String, String, CodeSpans)>,
}

/// Shared highlight spans for one fenced code block.
pub(super) type CodeSpans = Rc<Vec<(Range<usize>, gpui_kit::HighlightStyle)>>;

pub struct RenderedEditor<B: Hooks> {
    backend: Rc<B>,
    editor: Entity<DocumentEditor<B>>,
    /// The document's text as last read from or written to the source
    /// editor (or updated via live `preview_text`).
    text: String,
    /// Monotonic revision bumped whenever `text` or `units` changes.
    text_version: u64,
    /// Monotonic revision bumped whenever non-text UI state changes row heights
    /// (folds, callout collapse, properties collapse/types/menus, embeds, marks).
    ui_revision: u64,
    /// True when the last source value matches `self.text` directly (avoiding an
    /// 82 KiB clone in `last_source_text` on every local keystroke).
    last_source_matches_text: bool,
    /// Last value observed from `self.editor`'s body when `last_source_matches_text`
    /// is false (e.g. while `preview_text` diverges from an empty `body`).
    last_source_text: String,
    /// True while pushing a local mutation into `self.editor`, suppressing echo
    /// re-sync in `sync_from_source`.
    syncing_to_source: bool,
    /// Line-native Live Preview units (1:1 lines including blanks, plus
    /// multi-line FrontMatter / Code / Table blocks).
    units: Vec<LiveUnit>,
    /// Precomputed 1-based starting line numbers for `units` (`1:1` with `units`).
    unit_start_lines: Vec<usize>,
    /// Lazily computed `(start_char, end_char)` per unit, populated only when
    /// remote `carets` are non-empty.
    #[allow(clippy::type_complexity)]
    cached_char_ranges: Option<(u64, Rc<Vec<(usize, usize)>>)>,
    /// Last `text_version` for which `self.views` was pruned.
    last_views_pruned_version: Option<u64>,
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
    /// Last 0-based line observed from Neovim so vertical movement into a
    /// folded section knows whether to skip downward or upward.
    last_nvim_line: Option<usize>,
    /// Cached embedded-note excerpts keyed by raw embed spec (`target#heading`).
    embed_cache: HashMap<String, EmbedCacheEntry>,
    input: Entity<TextareaState>,
    /// The client's rendering of blocks, by their Markdown.
    views: HashMap<String, AnyView>,
    /// Relative attachment paths (`attachments/<name>`) mapped to their
    /// encrypted attachment identifiers for the current document.
    attachments: std::collections::BTreeMap<String, crate::shared::model::ItemId>,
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
    /// Visual window X coordinate preserved across consecutive vertical
    /// (`Up` / `Down`) arrow moves across block boundaries.
    preferred_x: Option<Pixels>,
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
    /// Painted top-of-body boundary (bottom Y of `DisplayRow::Header` when visible).
    header_bottom: Rc<Cell<Option<Pixels>>>,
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
    workspace_docs: Rc<std::cell::RefCell<HashMap<String, crate::shared::model::ItemId>>>,
    /// Document-level delta undo/redo stacks so undo survives Enter, line
    /// switches, and table edits without cloning full documents or clobbering
    /// concurrent remote edits.
    undo_stack: Vec<history::UndoEntry>,
    redo_stack: Vec<history::UndoEntry>,
    pending_undo: Option<history::PendingUndo>,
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
    /// Theme-scoped per-block syntax highlight cache (`(language, body) -> spans`).
    per_block_highlights: PerBlockHighlightCache,
    /// Document-level lazy code block highlight cache keyed by
    /// `(text_version, dark, theme)`, populated on demand only for visible
    /// `CodeLine` units.
    #[allow(clippy::type_complexity)]
    code_highlights_cache: Option<(u64, bool, SharedString, CodeBlockHighlights)>,
    /// The ranges comments are on, in characters of the document, and
    /// plugins' decorations of the block being edited.
    marks: Vec<crate::shared::comments::Mark>,
    plugin_marks: Vec<gpui_kit::component::input::TextDecoration>,
    /// Evaluated plugin inline part renders for `inline_text` (docs/plugins.md 6.4).
    inline_renders: Vec<(
        Range<usize>,
        crate::shared::plugins::editor_ext::InlineRender,
    )>,
    inline_text: String,
    inline_host: Option<(crate::shared::plugins::Host, String)>,
    inline_workbench: Option<WeakEntity<crate::shared::workbench::Workbench<B>>>,
    #[allow(clippy::type_complexity)]
    inline_views:
        Rc<std::cell::RefCell<HashMap<String, Entity<crate::shared::plugins::view::PluginView>>>>,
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
    /// Variable-height virtualized list state owning document scroll & row heights.
    list_state: ListState,
    display_rows: Vec<DisplayRow>,
    display_row_hashes: Vec<u64>,
    display_row_focus: Vec<Option<FocusHandle>>,
    active_list_ix: Option<usize>,
    last_display_meta: Option<DisplaySyncMeta>,
    /// Guard preventing re-entrant `sync_live_tokens` inside `cx.observe(&input)`.
    syncing_live_tokens: bool,
    /// Deferred fractional scroll target re-snapped after `List::prepaint` measures
    /// newly visible items at the destination.
    pending_scroll_fraction: Rc<Cell<Option<f32>>>,
    /// Last painted scrollbar Y offset, used to emit `Scrolled` during scrollbar thumb drags.
    last_painted_scroll_y: Rc<Cell<Pixels>>,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

/// Lazy block-level syntax highlight cache entry keyed by opening-fence byte
/// offset: `Some((body_start_byte, block_relative_spans))` for highlighted
/// blocks, or `None` for blocks with no highlightable language/body.
type CodeBlockHighlights = HashMap<usize, Option<(usize, CodeSpans)>>;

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

    #[cfg(test)]
    pub fn new(
        backend: Rc<B>,
        editor: Entity<DocumentEditor<B>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_with_docs(backend, editor, None, window, cx)
    }

    pub fn new_with_docs(
        backend: Rc<B>,
        editor: Entity<DocumentEditor<B>>,
        known_docs: Option<&[crate::shared::model::DocumentItem]>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let body = editor.read(cx).body().clone();
        let text = body.read(cx).value().to_string();
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .soft_wrap(true)
                .wrapping_indent(gpui_kit::base::input::WrappingIndent::None)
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
            // The caret moves without changing the text: re-sync per-token
            // Live Preview folding/unfolding on cursor overlap.
            cx.observe(&input, |this, _, cx| {
                this.sync_live_tokens(cx);
                cx.notify();
            }),
        ];
        let list_state =
            ListState::new(0, ListAlignment::Top, px(160.)).with_uniform_item_height(px(28.));
        let weak_for_scroll = cx.weak_entity();
        let pending_frac_for_wheel = Rc::new(Cell::new(None));
        let pending_frac_clear = pending_frac_for_wheel.clone();
        list_state.set_scroll_handler(move |_, window, cx| {
            pending_frac_clear.set(None);
            let weak = weak_for_scroll.clone();
            window.defer(cx, move |_, cx| {
                let _ = weak.update(cx, |_, cx| cx.emit(Scrolled));
            });
        });
        let units = split_live_units_with(&text, B::renders_block);
        let start_lines = unit_start_lines(&text, &units);
        let mut editor_view = Self {
            backend,
            editor,
            text,
            text_version: 1,
            ui_revision: 1,
            last_source_matches_text: true,
            last_source_text: String::new(),
            syncing_to_source: false,
            unit_start_lines: start_lines,
            units,
            cached_char_ranges: None,
            last_views_pruned_version: None,
            active: None,
            active_table: None,
            table_menu: None,
            callout_collapsed: HashMap::new(),
            folded_starts: std::collections::HashSet::new(),
            last_nvim_line: None,
            embed_cache: HashMap::new(),
            input,
            views: HashMap::new(),
            attachments: std::collections::BTreeMap::new(),
            carets: Vec::new(),
            remote_waiting: false,
            language: None,
            last_block: 0,
            preferred_col: None,
            preferred_x: None,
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
            header_bottom: Rc::new(Cell::new(None)),
            inline_math_pending: Rc::new(Cell::new(false)),
            _inline_math_watch: None,
            pending_click: Rc::new(Cell::new(None)),
            hovered_link_url: Rc::new(std::cell::RefCell::new(None)),
            pending_link_click: Rc::new(std::cell::RefCell::new(None)),
            workspace_docs: Rc::new(std::cell::RefCell::new(HashMap::new())),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            pending_undo: None,
            last_undo_typing: None,
            scroll_to_caret: Rc::new(Cell::new(false)),
            find: None,
            scroll_to_find_match: Rc::new(Cell::new(false)),
            drag_block: None,
            per_block_highlights: PerBlockHighlightCache::default(),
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
            list_state,
            display_rows: Vec::new(),
            display_row_hashes: Vec::new(),
            display_row_focus: Vec::new(),
            active_list_ix: None,
            last_display_meta: None,
            syncing_live_tokens: false,
            pending_scroll_fraction: pending_frac_for_wheel,
            last_painted_scroll_y: Rc::new(Cell::new(px(0.))),
            focus,
            _subscriptions: subscriptions,
        };
        editor_view.refresh_attachments(window, cx);
        if !editor_view.text.is_empty() {
            editor_view
                .backend
                .prepare_document_fonts(&editor_view.text, cx);
        }
        editor_view.schedule_syntax_warmup(cx);
        if let Some(docs) = known_docs {
            editor_view.set_workspace_docs(docs);
        } else {
            editor_view.refresh_workspace_docs(window, cx);
        }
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
        f32::from(self.list_state.scroll_px_offset_for_scrollbar().y)
    }

    #[cfg(any(test, feature = "perf-harness"))]
    pub fn scroll_by_pixels(&mut self, dy: f32, cx: &mut Context<Self>) -> bool {
        self.pending_scroll_fraction.set(None);
        let max_y = f32::from(self.list_state.max_offset_for_scrollbar().y);
        if max_y <= 1.0 {
            return false;
        }
        let cur = f32::from(self.list_state.scroll_px_offset_for_scrollbar().y);
        let next = (cur - dy).clamp(-max_y, 0.0);
        if (next - cur).abs() < 0.5 {
            // Wrap back to top if we reached the bottom so repeated wheel steps always move.
            self.list_state.scroll_to(ListOffset::default());
        } else {
            self.list_state.scroll_by(px(cur - next));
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

    /// Populates the wikilink hover cache directly from an already-loaded
    /// workspace document list without firing a redundant `documents()` RPC.
    pub(crate) fn set_workspace_docs(&self, docs: &[crate::shared::model::DocumentItem]) {
        let mut map = self.workspace_docs.borrow_mut();
        map.clear();
        for doc in docs {
            if !doc.is_folder() && doc.trashed.is_none() {
                let key = doc.title.trim().to_lowercase();
                if !key.is_empty() {
                    map.entry(key).or_insert(doc.resource);
                }
            }
        }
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
                    this.bump_ui_revision();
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

    fn schedule_syntax_warmup(&self, cx: &mut Context<Self>) {
        let mut langs: Vec<(String, String)> = Vec::new();
        for u in &self.units {
            if let LiveUnitKind::CodeFenceOpen {
                block_start,
                language,
                ..
            } = &u.kind
                && !language.is_empty()
                && !langs.iter().any(|(l, _)| l.eq_ignore_ascii_case(language))
            {
                let mut sample = self.code_block_body(*block_start);
                if sample.len() > 1024 {
                    let mut end = 1024;
                    while end > 0 && !sample.is_char_boundary(end) {
                        end -= 1;
                    }
                    sample.truncate(end);
                }
                langs.push((language.clone(), sample));
                if langs.len() >= 4 {
                    break;
                }
            }
        }
        if langs.is_empty() {
            return;
        }
        // Warm `syntect` syntax grammars once during post-load idle (outside
        // initial boot/open critical path) using the document's first block
        // per language so scrolling onto a code block never blocks a 60fps
        // frame compiling lazy regexes.
        cx.spawn(async move |this, cx| {
            let bg = cx.background_executor().clone();
            bg.timer(std::time::Duration::from_millis(250)).await;
            if this.upgrade().is_none() {
                return;
            }
            #[cfg(target_arch = "wasm32")]
            {
                for (idx, (lang, sample)) in langs.into_iter().enumerate() {
                    if idx > 0 {
                        bg.timer(std::time::Duration::from_millis(16)).await;
                        if this.upgrade().is_none() {
                            return;
                        }
                    }
                    crate::shared::code_colors::warm_syntax_for_language(&lang, &sample);
                }
            }
            #[cfg(not(target_arch = "wasm32"))]
            {
                bg.spawn(async move {
                    for (lang, sample) in langs {
                        crate::shared::code_colors::warm_syntax_for_language(&lang, &sample);
                    }
                })
                .await;
            }
        })
        .detach();
    }

    pub(super) fn bump_ui_revision(&mut self) {
        self.ui_revision = self.ui_revision.wrapping_add(1);
    }

    pub(super) fn resplit_units_in_place(&mut self) {
        self.units = if self.display_mode.is_source() {
            split_source_units(&self.text)
        } else {
            split_live_units_with(&self.text, B::renders_block)
        };
        self.unit_start_lines = unit_start_lines(&self.text, &self.units);
        self.text_version = self.text_version.wrapping_add(1);
        self.refresh_find_matches();
    }

    /// Shifts stored byte offsets in `self.folded_starts` and
    /// `self.callout_collapsed` across a replacement of `edit_range` with
    /// `inserted` so edits above folded headings/lists or collapsed callouts
    /// preserve their fold state.
    pub(super) fn shift_fold_offsets(&mut self, edit_range: Range<usize>, inserted: &str) {
        if self.folded_starts.is_empty() && self.callout_collapsed.is_empty() {
            return;
        }
        let delta = inserted.len() as isize - edit_range.len() as isize;
        if delta == 0 && edit_range.is_empty() {
            return;
        }
        let map_key = |key: usize| -> Option<usize> {
            if key < edit_range.start {
                Some(key)
            } else if edit_range.is_empty() && key == edit_range.start {
                if let Some(nl_pos) = inserted.rfind('\n') {
                    Some(key + nl_pos + 1)
                } else {
                    Some(key)
                }
            } else if key >= edit_range.end {
                Some((key as isize + delta) as usize)
            } else if key == edit_range.start && !inserted.contains('\n') {
                Some(key)
            } else {
                None
            }
        };
        if !self.folded_starts.is_empty() {
            self.folded_starts = self
                .folded_starts
                .iter()
                .filter_map(|&k| map_key(k))
                .collect();
        }
        if !self.callout_collapsed.is_empty() {
            self.callout_collapsed = self
                .callout_collapsed
                .iter()
                .filter_map(|(&k, &v)| map_key(k).map(|nk| (nk, v)))
                .collect();
        }
    }

    fn set_text_local(&mut self, text: String) {
        let needs_splice = self.pending_undo.is_some()
            || !self.folded_starts.is_empty()
            || !self.callout_collapsed.is_empty();
        if needs_splice
            && let Some((off, rem, ins)) = crate::shared::text::splice(&self.text, &text)
        {
            if self.pending_undo.is_some() {
                let deleted = self.text[off..off + rem].to_owned();
                let inserted = ins.to_owned();
                self.commit_pending_undo(off, &deleted, &inserted);
            }
            if !self.folded_starts.is_empty() || !self.callout_collapsed.is_empty() {
                self.shift_fold_offsets(off..(off + rem), ins);
            }
        } else {
            self.pending_undo = None;
        }
        self.text = text;
        self.resplit_units_in_place();
    }

    /// Pushes `self.text` (or a targeted `(range, replacement)` edit of it) to
    /// `self.editor` without triggering an echo re-read in `sync_from_source`,
    /// while still picking up any waiting remote merge applied during the call.
    pub(super) fn push_text_to_editor(
        &mut self,
        edit: Option<(Range<usize>, &str)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.last_source_text.clear();
        self.last_source_matches_text = true;
        self.syncing_to_source = true;
        match edit {
            Some((range, replacement)) => {
                let full_ref = &self.text;
                self.editor.update(cx, |editor, cx| {
                    editor.replace_range(range, replacement, full_ref, window, cx);
                });
            }
            None => {
                let cloned = self.text.clone();
                self.editor
                    .update(cx, |editor, cx| editor.replace_text(cloned, window, cx));
            }
        }
        self.syncing_to_source = false;
        if !self.editor.read(cx).body_matches(&self.text, cx) {
            self.sync_from_source(window, cx);
        }
    }

    fn active_unit(&self) -> Option<&LiveUnit> {
        let active = self.active.as_ref()?;
        let start_idx = self.units.partition_point(|u| u.range.end < active.start);
        self.units[start_idx..]
            .iter()
            .take_while(|u| u.range.start <= active.end)
            .find(|u| unit_overlaps_active(u, active))
    }

    /// Returns the index in `self.units` containing `byte_offset` in `O(log N)`.
    pub(super) fn unit_index_for_byte(&self, byte_offset: usize) -> Option<usize> {
        let start_idx = self.units.partition_point(|u| u.range.end < byte_offset);
        self.units[start_idx..]
            .iter()
            .enumerate()
            .take_while(|(_, u)| u.range.start <= byte_offset)
            .find(|(_, u)| {
                u.range.start <= byte_offset
                    && (byte_offset < u.range.end
                        || (u.range.is_empty() && byte_offset == u.range.start)
                        || byte_offset == u.range.end)
            })
            .map(|(off, _)| start_idx + off)
    }

    /// Returns the 1-based starting line number for byte `offset` using
    /// precomputed `self.unit_start_lines` in `O(log N)`.
    pub(super) fn start_line_at_byte(&self, offset: usize) -> usize {
        let clamped = offset.min(self.text.len());
        if self.units.is_empty() {
            return 1;
        }
        let idx = self
            .units
            .partition_point(|u| u.range.end < clamped)
            .min(self.units.len() - 1);
        let unit = &self.units[idx];
        let base_line = self.unit_start_lines.get(idx).copied().unwrap_or(1);
        if clamped <= unit.range.start {
            base_line
        } else {
            let end = clamped.min(unit.range.end).min(self.text.len());
            base_line
                + self.text.as_bytes()[unit.range.start..end]
                    .iter()
                    .filter(|&&b| b == b'\n')
                    .count()
        }
    }

    /// Finds the virtualized `List` index corresponding to `unit_index`, if currently visible/unfolded.
    pub(super) fn list_ix_for_unit(&self, unit_index: usize) -> Option<usize> {
        let unit_range = self.units.get(unit_index)?.range.clone();
        self.display_rows.iter().position(|row| match row {
            DisplayRow::Unit { unit_index: u } => *u == unit_index,
            DisplayRow::ActiveInput { range, .. } => {
                unit_overlaps_active(&self.units[unit_index], range) || *range == unit_range
            }
            _ => false,
        })
    }

    /// Scrolls `self.list_state` to bring `list_ix` into the mounted viewport
    /// only when `list_ix` is completely off-screen. When `list_ix` already
    /// intersects the viewport, row-level paint callbacks (`scroll_to_caret`,
    /// `scroll_to_find_match`, `scroll_to_selection_head`) adjust scroll by the
    /// exact caret/target margin without disturbing the current scroll anchor.
    pub(super) fn reveal_list_item_if_needed(
        &self,
        list_ix: usize,
        pre_sync_bounds: Option<Bounds<Pixels>>,
    ) {
        self.pending_scroll_fraction.set(None);
        let vp = self.list_state.viewport_bounds();
        if vp.size.height <= px(1.) {
            self.list_state.scroll_to_reveal_item(list_ix);
            return;
        }
        let scroll_top = self.list_state.logical_scroll_top();
        let is_offscreen = if list_ix < scroll_top.item_ix {
            true
        } else if list_ix == scroll_top.item_ix {
            false
        } else if let Some(b) = self.list_state.bounds_for_item(list_ix).or(pre_sync_bounds) {
            b.top() >= vp.bottom() || b.bottom() <= vp.top()
        } else {
            let mut nearest_measured = None;
            for prev_ix in (scroll_top.item_ix..list_ix).rev() {
                if let Some(prev_b) = self.list_state.bounds_for_item(prev_ix) {
                    nearest_measured = Some((prev_ix, prev_b));
                    break;
                }
            }
            match nearest_measured {
                Some((prev_ix, prev_b)) => {
                    let unmeasured_between = list_ix - 1 - prev_ix;
                    if prev_b.bottom() >= vp.bottom() {
                        true
                    } else if unmeasured_between <= 1 {
                        false
                    } else {
                        prev_b.bottom() + px(28.) * (unmeasured_between as f32) >= vp.bottom()
                    }
                }
                None => {
                    px(28.) * ((list_ix - scroll_top.item_ix) as f32) - scroll_top.offset_in_item
                        >= vp.size.height
                }
            }
        };
        if is_offscreen {
            self.list_state.scroll_to_reveal_item(list_ix);
        }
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
        self.finish_mouse_drag(cx);
        self.last_undo_typing = None;
        self.pending_click.set(None);
        self.clear_input_tokens(cx);
        cx.notify();
    }

    /// Drops cached transcluded note bodies so edits to embedded documents
    /// show up without reopening the tab.
    pub fn invalidate_embeds(&mut self, cx: &mut Context<Self>) {
        if !self.embed_cache.is_empty() {
            self.embed_cache.clear();
            self.bump_ui_revision();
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
            if self.last_source_matches_text {
                self.last_source_text = std::mem::take(&mut self.text);
                self.last_source_matches_text = false;
            }
            self.set_text_local(text);
            cx.notify();
        }
    }

    #[cfg(test)]
    pub fn scroll_offset(&self) -> Point<Pixels> {
        self.list_state.scroll_px_offset_for_scrollbar()
    }

    pub fn scroll_fraction(&self) -> Option<f32> {
        crate::shared::preview::scroll_fraction(
            -self.list_state.scroll_px_offset_for_scrollbar().y,
            self.list_state.max_offset_for_scrollbar().y,
        )
    }

    pub fn set_scroll_fraction(&mut self, fraction: f32, cx: &mut Context<Self>) {
        let clamped = fraction.clamp(0., 1.);
        let range = self.list_state.max_offset_for_scrollbar().y;
        if range > px(1.) {
            self.pending_scroll_fraction.set(Some(clamped));
            self.list_state
                .set_offset_from_scrollbar(point(px(0.), -range * clamped));
            cx.notify();
        }
    }

    #[cfg(test)]
    pub fn image_ready(&self, id: crate::shared::model::ItemId, cx: &App) -> bool {
        self.views.values().any(|view| {
            view.clone()
                .downcast::<crate::shared::preview::Preview>()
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
                return Some(crate::shared::comments::char_range(&self.text, &(from..to)));
            }
        }
        let active = self.active.as_ref()?;
        let input = self.input.read(cx);
        let selected = input.selected_range();
        if selected.is_empty() {
            return None;
        }
        let start = presence::char_offset(&self.text, active.start);
        let local = crate::shared::comments::char_range(&input.value(), &selected);
        Some(start + local.start..start + local.end)
    }
}
