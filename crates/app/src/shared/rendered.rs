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
    Enter, IndentInline, InputEvent, InputState, OutdentInline, Paste, Position, Redo,
    TextareaState, Undo,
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
    ActiveBlockStyle, LiveUnit, LiveUnitKind, active_block_style, frontmatter_line_decorations,
    inline_decorations, math_block_body, parse_gfm_table, split_live_units_with,
    split_source_units, table_line_decorations, unit_typography,
};
use super::text::{line_and_column, map_offset};
use super::theme_parts::{self, Themed as _, content_chain, editor_chain, within};
use super::workbench::Hooks;
use crate::i18n::tr;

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
pub(super) enum ActivePropEdit {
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
    pub(super) fn key(&self) -> Option<&str> {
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
pub(super) struct TextHitSegment {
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
pub(super) struct UnitHitEntry {
    pub range: Range<usize>,
    pub bounds: Bounds<Pixels>,
    pub is_active: bool,
    pub segments: Vec<TextHitSegment>,
}

/// Active pointer drag-selection state.
#[derive(Clone, Copy, Debug)]
pub(super) struct MouseDragSelection {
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

/// Time window (ms) for coalescing consecutive single-character edits.
const UNDO_COALESCE_MS: u64 = 800;

/// Maximum number of document-level undo snapshots kept per open tab.
const MAX_UNDO: usize = 500;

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

    #[cfg(test)]
    pub fn text(&self) -> &str {
        &self.text
    }

    #[cfg(test)]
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

    /// Start byte offset of the fenced code block containing the active line,
    /// if the caret is currently on any line of a normal fenced code block.
    fn active_code_block_start(&self) -> Option<usize> {
        match self.active_unit()?.kind {
            LiveUnitKind::CodeFenceOpen { block_start, .. }
            | LiveUnitKind::CodeLine { block_start, .. }
            | LiveUnitKind::CodeFenceClose { block_start } => Some(block_start),
            _ => None,
        }
    }

    /// Returns the raw code body (excluding opening/closing fences) for the
    /// fenced code block starting at `block_start`.
    pub(super) fn code_block_body(&self, block_start: usize) -> String {
        let mut lines = Vec::new();
        for unit in &self.units {
            if let LiveUnitKind::CodeLine {
                block_start: bs, ..
            } = unit.kind
                && bs == block_start
                && unit.range.end <= self.text.len()
            {
                lines.push(&self.text[unit.range.clone()]);
            }
        }
        lines.join("\n")
    }

    /// Computes syntax highlights for a single `CodeLine` by highlighting its
    /// enclosing fenced code block as a whole and slicing to `line_range`.
    fn code_line_highlights(
        &self,
        block_start: usize,
        line_range: &Range<usize>,
        cx: &App,
    ) -> Vec<(Range<usize>, gpui_kit::HighlightStyle)> {
        if line_range.is_empty() {
            return Vec::new();
        }
        let mut language = "";
        let mut body_start = None;
        let mut body_end = 0;
        for unit in &self.units {
            match &unit.kind {
                LiveUnitKind::CodeFenceOpen {
                    block_start: bs,
                    language: lang,
                    ..
                } if *bs == block_start => {
                    language = lang.as_str();
                }
                LiveUnitKind::CodeLine {
                    block_start: bs, ..
                } if *bs == block_start => {
                    if body_start.is_none() {
                        body_start = Some(unit.range.start);
                    }
                    body_end = unit.range.end;
                }
                _ => {}
            }
        }
        let Some(body_start) = body_start else {
            return Vec::new();
        };
        if language.is_empty()
            || body_end > self.text.len()
            || line_range.start < body_start
            || line_range.end > body_end
        {
            return Vec::new();
        }
        let spans = super::code_colors::highlight_code_block(
            language,
            &self.text[body_start..body_end],
            cx,
        );
        slice_code_highlights(&spans, body_start, line_range)
    }

    /// Returns cached syntax-highlighted spans for fenced code blocks,
    /// recomputing only when the document text or active theme changes.
    fn compute_code_block_highlights(&mut self, cx: &App) -> Rc<CodeBlockHighlights> {
        let is_dark = cx.theme().is_dark();
        let theme_name = cx.theme().highlight_theme.name.clone();
        if let Some((cached_text, cached_dark, cached_theme, cached)) = &self.code_highlights_cache
            && *cached_dark == is_dark
            && *cached_theme == theme_name
            && *cached_text == self.text
        {
            return Rc::clone(cached);
        }
        let mut out = HashMap::new();
        let mut i = 0;
        while i < self.units.len() {
            if let LiveUnitKind::CodeFenceOpen {
                block_start,
                language,
                ..
            } = &self.units[i].kind
            {
                let block_start = *block_start;
                let mut body_start = None;
                let mut body_end = 0;
                let mut j = i + 1;
                while j < self.units.len() {
                    if let LiveUnitKind::CodeLine {
                        block_start: bs, ..
                    } = self.units[j].kind
                        && bs == block_start
                    {
                        if body_start.is_none() {
                            body_start = Some(self.units[j].range.start);
                        }
                        body_end = self.units[j].range.end;
                        j += 1;
                    } else {
                        break;
                    }
                }
                if !language.is_empty()
                    && let Some(body_start) = body_start
                    && body_end <= self.text.len()
                    && body_start < body_end
                {
                    let spans = super::code_colors::highlight_code_block(
                        language,
                        &self.text[body_start..body_end],
                        cx,
                    );
                    out.insert(block_start, (body_start, spans));
                }
                i = j;
            } else {
                i += 1;
            }
        }
        let result = Rc::new(out);
        self.code_highlights_cache = Some((
            self.text.clone(),
            is_dark,
            theme_name.into(),
            Rc::clone(&result),
        ));
        result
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

    /// Records the current document text and caret position before a discrete
    /// local mutation so Ctrl/Cmd+Z can undo across line boundaries.
    pub(super) fn record_undo(&mut self, caret_doc: usize) {
        self.last_undo_typing = None;
        self.push_undo_snapshot(caret_doc);
    }

    /// Records an undo snapshot for incremental typing/backspacing, coalescing
    /// consecutive single-character edits in the same direction within
    /// [`UNDO_COALESCE_MS`] so long typing sessions don't exhaust undo history.
    pub(super) fn record_undo_typing(
        &mut self,
        prev_caret_doc: usize,
        next_caret_doc: usize,
        old_slice: &str,
        new_slice: &str,
    ) {
        let now = super::text::now_millis();
        let old_chars = old_slice.chars().count();
        let new_chars = new_slice.chars().count();
        let char_delta = new_chars.abs_diff(old_chars);
        let is_insert = new_chars > old_chars;
        let has_newline_change = old_slice.matches('\n').count() != new_slice.matches('\n').count();
        let inserted_whitespace = is_insert
            && char_delta == 1
            && new_slice
                .as_bytes()
                .iter()
                .filter(|b| b.is_ascii_whitespace())
                .count()
                > old_slice
                    .as_bytes()
                    .iter()
                    .filter(|b| b.is_ascii_whitespace())
                    .count();
        let single_char_edit = !has_newline_change && !inserted_whitespace && char_delta == 1;
        let can_coalesce = single_char_edit
            && !self.undo_stack.is_empty()
            && self.last_undo_typing.is_some_and(|prev| {
                prev.was_insert == is_insert
                    && now.saturating_sub(prev.at_ms) <= UNDO_COALESCE_MS
                    && prev_caret_doc.abs_diff(prev.caret_doc) <= 4
            });
        if can_coalesce {
            self.last_undo_typing = Some(UndoTypingState {
                at_ms: now,
                caret_doc: next_caret_doc,
                was_insert: is_insert,
            });
            self.redo_stack.clear();
            return;
        }
        self.push_undo_snapshot(prev_caret_doc);
        if single_char_edit {
            self.last_undo_typing = Some(UndoTypingState {
                at_ms: now,
                caret_doc: next_caret_doc,
                was_insert: is_insert,
            });
        } else {
            self.last_undo_typing = None;
        }
    }

    fn push_undo_snapshot(&mut self, caret_doc: usize) {
        let caret = caret_doc.min(self.text.len());
        if self
            .undo_stack
            .last()
            .is_some_and(|(prev, _)| prev == &self.text)
        {
            return;
        }
        if self.undo_stack.len() >= MAX_UNDO {
            self.undo_stack.remove(0);
        }
        self.undo_stack.push((self.text.clone(), caret));
        self.redo_stack.clear();
    }

    /// Undoes the last local document edit across lines in Rendered mode.
    pub fn undo(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.read_only || !self.editor.read(cx).editable() {
            return false;
        }
        let Some((prev_text, prev_caret)) = self.undo_stack.pop() else {
            return false;
        };
        self.last_undo_typing = None;
        let cur_caret = self
            .active
            .as_ref()
            .map(|r| r.start + self.input.read(cx).cursor().min(r.len()))
            .unwrap_or(0);
        self.redo_stack.push((self.text.clone(), cur_caret));
        self.apply_history_snapshot(prev_text, prev_caret, window, cx);
        true
    }

    /// Redoes the last undone document edit in Rendered mode.
    pub fn redo(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.read_only || !self.editor.read(cx).editable() {
            return false;
        }
        let Some((next_text, next_caret)) = self.redo_stack.pop() else {
            return false;
        };
        self.last_undo_typing = None;
        let cur_caret = self
            .active
            .as_ref()
            .map(|r| r.start + self.input.read(cx).cursor().min(r.len()))
            .unwrap_or(0);
        self.undo_stack.push((self.text.clone(), cur_caret));
        self.apply_history_snapshot(next_text, next_caret, window, cx);
        true
    }

    fn apply_history_snapshot(
        &mut self,
        text: String,
        caret: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_table = None;
        self.table_menu = None;
        self.doc_selection = None;
        self.set_text_local(text.clone());
        self.editor
            .update(cx, |editor, cx| editor.replace_text(text, window, cx));
        let caret = boundary(&self.text, caret);
        if let Some(unit) = self
            .units
            .iter()
            .find(|u| caret >= u.range.start && caret <= u.range.end)
            .cloned()
        {
            if unit.kind == LiveUnitKind::Table {
                self.edit_table_cell_in_range_at(unit.range, 0, 0, false, window, cx);
            } else {
                let local = caret.saturating_sub(unit.range.start);
                self.edit_range_at(unit.range, local, window, cx);
            }
        } else {
            self.active = None;
            cx.notify();
        }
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

    pub(crate) fn input_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(cell) = self.active_table.clone() {
            if cell.table_range.end > self.text.len() {
                self.active_table = None;
                return;
            }
            let value = self.input.read(cx).value().to_string();
            let Some(mut table) = parse_gfm_table(&self.text[cell.table_range.clone()]) else {
                return;
            };
            if table.cell(cell.row, cell.col) == value {
                return;
            }
            table.set_cell(cell.row, cell.col, value);
            self.apply_table_edit(
                cell.table_range,
                table,
                Some((cell.row, cell.col)),
                false,
                window,
                cx,
            );
            return;
        }
        let Some(range) = self.active.clone() else {
            return;
        };
        let mut value = self.input.read(cx).value().to_string();
        if self.text[range.clone()] == value {
            return;
        }
        let prev_caret = range.start + self.input.read(cx).cursor().min(range.len());
        let next_caret = range.start + self.input.read(cx).cursor().min(value.len());
        let old_slice = self.text[range.clone()].to_owned();
        self.record_undo_typing(prev_caret, next_caret, &old_slice, &value);
        // Auto-close `` ``` `` / `~~~` immediately on the 3rd delimiter char.
        if !self.input.read(cx).is_composing() {
            let mut candidate = String::with_capacity(self.text.len() + value.len());
            candidate.push_str(&self.text[..range.start]);
            candidate.push_str(&value);
            candidate.push_str(&self.text[range.end..]);
            let doc_cursor = range.start + self.input.read(cx).cursor().min(value.len());
            if let Some((closed_doc, new_doc_cursor)) =
                super::lists::auto_close_fence_on_type(self.text.len(), &candidate, doc_cursor)
            {
                let added = closed_doc.len() - candidate.len();
                let new_val = closed_doc[range.start..range.start + value.len() + added].to_owned();
                let local_caret = new_doc_cursor.saturating_sub(range.start);
                self.input.update(cx, |input, cx| {
                    input.set_value(new_val.clone(), window, cx);
                    let (l, c) = line_and_column(&new_val, local_caret);
                    input.set_cursor_position(Position::new(l, c), window, cx);
                });
                value = new_val;
            }
        }
        let mut local = String::with_capacity(self.text.len() + value.len());
        local.push_str(&self.text[..range.start]);
        local.push_str(&value);
        local.push_str(&self.text[range.end..]);
        // Others' changes that arrived while text was composed are kept.
        let current = self.editor.read(cx).body().read(cx).value().to_string();
        let (text, start) = if current == self.text {
            (local.clone(), range.start)
        } else {
            (
                rebase(&self.text, &local, &current),
                boundary(&current, map_offset(&self.text, &current, range.start)),
            )
        };
        self.remote_waiting = false;
        let end = boundary(&text, map_offset(&local, &text, range.start + value.len())).max(start);
        if text[start..end] != value {
            let source = text[start..end].to_owned();
            let caret = map_offset(&value, &source, self.input.read(cx).cursor());
            self.input.update(cx, |input, cx| {
                input.set_value(source.clone(), window, cx);
                let (line, column) = line_and_column(&source, caret);
                input.set_cursor_position(Position::new(line, column), window, cx);
            });
        }
        let was_input_focused = self.input.focus_handle(cx).is_focused(window);
        self.preferred_col = None;
        self.active = Some(start..end);
        self.scroll_to_caret.set(true);
        self.set_text_local(text.clone());
        self.editor
            .update(cx, |editor, cx| editor.replace_text(text, window, cx));
        let nvim_non_insert =
            self.editor.read(cx).nvim_ready() && !self.editor.read(cx).nvim_is_insert();
        if !nvim_non_insert {
            self.snap_active_to_cursor(window, cx);
        }
        if self.editor.read(cx).nvim_is_insert()
            && let Some(active) = &self.active
        {
            let doc_cursor = active.start + self.input.read(cx).cursor().min(active.len());
            self.editor.update(cx, |editor, cx| {
                editor.sync_body_cursor_offset(doc_cursor, window, cx);
            });
        }
        if was_input_focused && !self.input.focus_handle(cx).is_focused(window) {
            self.input.update(cx, |input, cx| input.focus(window, cx));
        }
        self.decorate(cx);
        cx.notify();
    }

    /// Releases completed lines back to rendered view as soon as the user
    /// presses Enter inside a single-line unit (Paragraph, Heading, ListItem,
    /// Quote, Blank). Multi-line blocks (`FrontMatter`, `Code`, `Table`) stay
    /// whole until the caret leaves them.
    fn snap_active_to_cursor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(active) = self.active.clone() else {
            return;
        };
        let (value, cursor, composing) = {
            let input = self.input.read(cx);
            (
                input.value().to_string(),
                input.cursor(),
                input.is_composing(),
            )
        };
        if composing || !value.contains('\n') {
            return;
        }
        let cursor = cursor.min(value.len());
        let doc_cursor = active.start + cursor;

        let overlapping: Vec<&LiveUnit> = self
            .units
            .iter()
            .filter(|u| unit_overlaps_active(u, &active))
            .collect();

        // Keep multi-line blocks (Code, Table, FrontMatter) whole while the
        // caret is still inside that block; once the caret moves onto a line
        // outside the block (e.g. pressing Enter after a closing ``` fence),
        // release the completed block and focus the new line.
        if overlapping.iter().any(|u| {
            u.kind.is_multiline_block() && doc_cursor >= u.range.start && doc_cursor <= u.range.end
        }) {
            return;
        }

        if overlapping.len() >= 2 {
            let target = overlapping
                .iter()
                .find(|u| doc_cursor >= u.range.start && doc_cursor <= u.range.end)
                .map(|u| u.range.clone())
                .unwrap_or(doc_cursor..doc_cursor);
            let caret = doc_cursor.saturating_sub(target.start);
            self.edit_range_at(target, caret, window, cx);
        }
    }

    /// Takes in the source editor's text after changes from others.
    fn sync_from_source(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.editor.read(cx).body().read(cx).value().to_string();
        if current == self.last_source_text {
            return;
        }
        self.last_source_text = current.clone();
        if current == self.text {
            return;
        }
        if self.input.read(cx).is_composing() {
            // Replacing the edited block's text would end the composition.
            self.remote_waiting = true;
            return;
        }
        self.remote_waiting = false;
        // An empty document is edited at once; when its text arrives before
        // anything was typed, as for a document opened before its text was
        // read, the text is shown rendered instead.
        if self.text.trim().is_empty()
            && !current.trim().is_empty()
            && self.input.read(cx).value().is_empty()
        {
            self.active = None;
        }
        let prev_active = self.active.clone();
        let old_caret = self.input.read(cx).cursor();
        let mapped = prev_active.as_ref().map(|active| {
            let start = boundary(&current, map_offset(&self.text, &current, active.start));
            let caret = boundary(
                &current,
                map_offset(&self.text, &current, active.start + old_caret),
            );
            (start, caret)
        });
        let prev_table_start = self.active_table.as_ref().map(|cell| {
            boundary(
                &current,
                map_offset(&self.text, &current, cell.table_range.start),
            )
        });
        self.doc_selection = None;
        self.set_text_local(current);
        if let Some(mapped_table_start) = prev_table_start {
            let remapped = self.units.iter().find_map(|u| {
                if u.kind == LiveUnitKind::Table
                    && mapped_table_start >= u.range.start
                    && mapped_table_start <= u.range.end
                    && let Some(table) = parse_gfm_table(&self.text[u.range.clone()])
                {
                    Some((u.range.clone(), table.row_count(), table.col_count()))
                } else {
                    None
                }
            });
            match (self.active_table.as_mut(), remapped) {
                (Some(cell), Some((range, rows, cols))) if cell.row < rows && cell.col < cols => {
                    cell.table_range = range;
                }
                _ => {
                    self.active_table = None;
                    self.table_menu = None;
                }
            }
        }
        if self.text.contains("attachments/") {
            self.refresh_attachments(window, cx);
        }
        if let Some((mapped_start, mapped_caret)) = mapped {
            // Snap the active range to the full enclosing live unit so text
            // inserted at the start or end of the active line by a remote
            // collaborator is included in the active input instead of hidden
            // outside `start..end`.
            let new_range = self
                .units
                .iter()
                .find(|u| mapped_start >= u.range.start && mapped_start <= u.range.end)
                .or_else(|| {
                    self.units
                        .iter()
                        .find(|u| mapped_caret >= u.range.start && mapped_caret <= u.range.end)
                })
                .map(|u| u.range.clone())
                .unwrap_or(0..self.text.len());
            let source = self.text[new_range.clone()].to_owned();
            let local_caret = boundary(&source, mapped_caret.saturating_sub(new_range.start));
            self.preferred_col = None;
            self.active = Some(new_range);
            let value = self.input.read(cx).value().to_string();
            if source != value {
                let focused = self.input.focus_handle(cx).is_focused(window);
                self.input.update(cx, |input, cx| {
                    input.set_value(source.clone(), window, cx);
                    if focused {
                        let (line, column) = line_and_column(&source, local_caret);
                        input.set_cursor_position(Position::new(line, column), window, cx);
                    }
                });
            }
        }
        self.decorate(cx);
        cx.notify();
    }

    /// Draws over the block being edited: others' carets, plugins'
    /// decorations, and the ranges comments are on.
    fn decorate(&mut self, cx: &mut Context<Self>) {
        let decorations = match &self.active {
            Some(active) => {
                let source = self.input.read(cx).value().to_string();
                let start = presence::char_offset(&self.text, active.start);
                self.caret_marks = presence::caret_marks(&source, start, &self.carets, cx);
                let mut decorations = match self.active_unit().map(|u| &u.kind) {
                    Some(LiveUnitKind::CodeLine { block_start, .. }) => self
                        .code_line_highlights(*block_start, active, cx)
                        .into_iter()
                        .map(|(range, style)| {
                            gpui_kit::component::input::TextDecoration::new(range, style)
                        })
                        .collect(),
                    Some(
                        LiveUnitKind::CodeFenceOpen { .. } | LiveUnitKind::CodeFenceClose { .. },
                    ) => {
                        if source.is_empty() {
                            Vec::new()
                        } else {
                            vec![gpui_kit::component::input::TextDecoration::new(
                                0..source.len(),
                                gpui_kit::HighlightStyle {
                                    color: Some(cx.theme().muted_foreground.opacity(0.65)),
                                    ..Default::default()
                                },
                            )]
                        }
                    }
                    Some(LiveUnitKind::FrontMatterLine { is_delimiter }) => {
                        frontmatter_line_decorations(&source, *is_delimiter, cx)
                    }
                    Some(LiveUnitKind::TableLine) => table_line_decorations(&source, cx),
                    Some(LiveUnitKind::Rule) if self.display_mode.is_source() => {
                        if source.is_empty() {
                            Vec::new()
                        } else {
                            vec![gpui_kit::component::input::TextDecoration::new(
                                0..source.len(),
                                gpui_kit::HighlightStyle {
                                    color: Some(cx.theme().muted_foreground.opacity(0.6)),
                                    ..Default::default()
                                },
                            )]
                        }
                    }
                    _ => inline_decorations(&source, cx),
                };
                decorations.extend(presence::decorations(&source, start, &self.carets, cx));
                decorations.extend(self.plugin_marks.iter().cloned());
                let length = source.chars().count();
                let warning = cx.theme().warning;
                for mark in &self.marks {
                    let from = mark.range.start.saturating_sub(start).min(length);
                    let to = mark.range.end.saturating_sub(start).min(length);
                    if mark.range.end > start && from < to {
                        decorations.push(gpui_kit::component::input::TextDecoration::new(
                            super::comments::byte_range(&source, &(from..to)),
                            comment_mark(warning, mark.active),
                        ));
                    }
                }
                // Neovim search highlights (`hlsearch`/`incsearch`), Visual
                // selection, and block cursor inside the active block.
                if self.editor.read(cx).nvim_ready() {
                    let (mode, line, col, selection, search_matches) = {
                        let st = self.editor.read(cx).nvim_state();
                        (
                            st.mode,
                            st.line,
                            st.col,
                            st.selection,
                            st.search_matches.clone(),
                        )
                    };
                    let primary = cx.theme().primary;
                    if !search_matches.is_empty() {
                        let cursor_off =
                            super::nvim::nvim_pos_to_byte_offset(&self.text, line, col);
                        for doc_range in
                            super::nvim::search_match_byte_ranges(&self.text, &search_matches)
                        {
                            let s = doc_range.start.max(active.start);
                            let e = doc_range.end.min(active.end);
                            if s < e {
                                let is_cur =
                                    cursor_off >= doc_range.start && cursor_off < doc_range.end;
                                decorations.push(gpui_kit::component::input::TextDecoration::new(
                                    (s - active.start)..(e - active.start),
                                    gpui_kit::HighlightStyle {
                                        background_color: Some(warning.opacity(if is_cur {
                                            0.52
                                        } else {
                                            0.28
                                        })),
                                        ..Default::default()
                                    },
                                ));
                            }
                        }
                    }
                    if let Some(sel) = selection {
                        for doc_range in super::nvim::visual_byte_ranges(&self.text, mode, sel) {
                            let s = doc_range.start.max(active.start);
                            let e = doc_range.end.min(active.end);
                            if s < e {
                                decorations.push(gpui_kit::component::input::TextDecoration::new(
                                    (s - active.start)..(e - active.start),
                                    gpui_kit::HighlightStyle {
                                        background_color: Some(primary.opacity(0.24)),
                                        ..Default::default()
                                    },
                                ));
                            }
                        }
                    }
                    if !matches!(mode, super::nvim::NvimMode::Insert)
                        && let Some(doc_range) =
                            super::nvim::block_cursor_byte_range(&self.text, line, col)
                    {
                        let s = doc_range.start.max(active.start);
                        let e = doc_range.end.min(active.end);
                        if s < e {
                            decorations.push(gpui_kit::component::input::TextDecoration::new(
                                (s - active.start)..(e - active.start),
                                mode.cursor_highlight(cx),
                            ));
                        }
                    }
                }
                decorations
            }
            None => {
                self.caret_marks.clear();
                if self.active_table.is_some() {
                    let source = self.input.read(cx).value().to_string();
                    inline_decorations(&source, cx)
                } else {
                    Vec::new()
                }
            }
        };
        self.input
            .update(cx, |input, cx| input.set_decorations(decorations, cx));
    }

    /// Marks the ranges comments are on, in characters of the document.
    pub fn set_marks(&mut self, marks: Vec<super::comments::Mark>, cx: &mut Context<Self>) {
        if self.marks != marks {
            self.marks = marks;
            self.decorate(cx);
            cx.notify();
        }
    }

    /// The comment marks, for tests.
    #[cfg(test)]
    pub fn marks(&self) -> &[super::comments::Mark] {
        &self.marks
    }

    /// Draws plugins' decorations over the block being edited.
    pub fn set_plugin_marks(
        &mut self,
        marks: Vec<gpui_kit::component::input::TextDecoration>,
        cx: &mut Context<Self>,
    ) {
        self.plugin_marks = marks;
        self.decorate(cx);
    }

    /// Updates evaluated plugin inline part renders for the document (section 6.4).
    pub fn set_inline_renders(
        &mut self,
        host: Option<super::plugins::Host>,
        workbench: Option<WeakEntity<super::workbench::Workbench<B>>>,
        document: String,
        text: String,
        renders: Vec<(Range<usize>, super::plugins::editor_ext::InlineRender)>,
        cx: &mut Context<Self>,
    ) {
        let changed = self.inline_renders != renders || self.inline_text != text;
        self.inline_host = host.map(|h| (h, document));
        self.inline_workbench = workbench;
        self.inline_text = text;
        self.inline_renders = renders;
        if changed {
            self.inline_views.borrow_mut().clear();
            cx.notify();
        }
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

mod find;
mod helpers;
mod inline;
mod navigation;
mod nvim;
mod props;
mod render;
mod selection;
mod table;
mod table_render;
mod unit_render;

use helpers::*;

#[cfg(test)]
mod tests {
    use super::{line_number_at, rebase, relative_line_number_label, resolve_hover_document_url};
    use crate::shared::model::ItemId;
    use std::collections::HashMap;

    #[test]
    fn local_edits_apply_on_top_of_others() {
        assert_eq!(
            rebase("# A\n\nbody", "# A\n\nbody text", "# A!\n\nbody"),
            "# A!\n\nbody text"
        );
        assert_eq!(rebase("same", "same", "other"), "other");
    }

    #[test]
    fn hybrid_relative_line_numbers() {
        assert_eq!(line_number_at("a\nb\nc", 0), 1);
        assert_eq!(line_number_at("a\nb\nc", 2), 2);
        assert_eq!(line_number_at("a\nb\nc", 4), 3);
        assert_eq!(relative_line_number_label(5, 5), "5");
        assert_eq!(relative_line_number_label(2, 5), "3");
        assert_eq!(relative_line_number_label(9, 5), "4");
    }

    #[test]
    fn resolves_wikilink_titles_for_hover_preview() {
        let ws = ItemId([1; 16]);
        let doc = ItemId([2; 16]);
        let mut docs = HashMap::new();
        docs.insert("markdown 記法ガイド".to_owned(), doc);
        let expected = crate::shared::links::document_link(ws, doc);
        assert_eq!(
            resolve_hover_document_url("Markdown 記法ガイド", ws, &docs),
            Some(expected.clone())
        );
        assert_eq!(
            resolve_hover_document_url("Markdown 記法ガイド#テーブル", ws, &docs),
            Some(expected.clone())
        );
        assert_eq!(
            resolve_hover_document_url(&expected, ws, &docs),
            Some(expected)
        );
        assert_eq!(
            resolve_hover_document_url("https://example.com", ws, &docs),
            None
        );
        assert_eq!(resolve_hover_document_url("#テーブル", ws, &docs), None);
    }

    #[test]
    fn selection_byte_mapping_overlays_word_bounds_and_auto_scroll() {
        use super::{compute_drag_scroll_delta, overlay_background_highlights, word_range_at};
        use crate::shared::rendered_markdown::{
            map_display_byte_to_source_byte, map_source_byte_to_display_byte,
        };
        use gpui_kit::{Bounds, HighlightStyle, Hsla, point, px, size};

        let raw = "Hello **world**!";
        let display = "Hello world!";
        assert_eq!(map_source_byte_to_display_byte(raw, display, 0), 0);
        assert_eq!(map_source_byte_to_display_byte(raw, display, 8), 6);
        assert_eq!(map_source_byte_to_display_byte(raw, display, 13), 11);
        assert_eq!(map_display_byte_to_source_byte(raw, display, 0), 0);
        assert_eq!(map_display_byte_to_source_byte(raw, display, 6), 6);
        assert_eq!(map_display_byte_to_source_byte(raw, display, 11), 13);
        assert_eq!(
            map_display_byte_to_source_byte(raw, display, display.len()),
            raw.len()
        );

        let bg = Hsla {
            h: 0.5,
            s: 0.5,
            l: 0.5,
            a: 0.25,
        };
        let fg = Hsla {
            h: 0.1,
            s: 0.5,
            l: 0.5,
            a: 1.0,
        };
        let base = vec![(
            0..10,
            HighlightStyle {
                color: Some(fg),
                ..Default::default()
            },
        )];
        let merged = overlay_background_highlights(12, base, &[(4..8, bg)]);
        assert_eq!(merged.len(), 3);
        assert_eq!(merged[0].0, 0..4);
        assert_eq!(merged[0].1.background_color, None);
        assert_eq!(merged[1].0, 4..8);
        assert_eq!(merged[1].1.color, Some(fg));
        assert_eq!(merged[1].1.background_color, Some(bg));
        assert_eq!(merged[2].0, 8..10);
        assert_eq!(merged[2].1.background_color, None);

        assert_eq!(word_range_at("alpha beta_1 gamma", 8), 6..12);
        assert_eq!(word_range_at("alpha\nbeta", 7), 6..10);

        let viewport = Bounds::new(point(px(0.), px(100.)), size(px(400.), px(300.)));
        assert!(compute_drag_scroll_delta(px(250.), viewport).is_none());
        let up = compute_drag_scroll_delta(px(90.), viewport).unwrap();
        assert!(up < px(0.));
        let down = compute_drag_scroll_delta(px(420.), viewport).unwrap();
        assert!(down > px(0.));
    }
}
