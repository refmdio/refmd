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
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::input::{
    Enter, IndentInline, OutdentInline, Paste, Position, Redo, TextareaState, Undo,
};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::text::{RangeHighlight, TextView, TextViewState};
use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::blocks::{Block, BlockKind, block_at, split};
use super::editor::{DocumentEditor, EditorEvent};
use super::lists::Key as ListKey;
use super::presence::{self, Caret};
use super::rendered_markdown::{
    ActiveBlockStyle, LiveUnit, LiveUnitKind, ParsedTable, TableAlign, active_block_style,
    callout_body_lines, inline_decorations, map_source_char_to_display_byte, math_block_body,
    parse_gfm_table, render_inline_styled, split_live_units_with, toggle_inline_format,
    unit_typography,
};
use super::text::{line_and_column, map_offset};
use super::theme_parts::{self, Themed as _, block_part, content_chain, editor_chain, within};
use super::workbench::Hooks;
use crate::i18n::tr;

type PendingClick = Rc<Cell<Option<(usize, Point<Pixels>)>>>;
type HoveredLink = Rc<std::cell::RefCell<Option<(SharedString, Point<Pixels>)>>>;

/// Emitted after the rendered/view page scrolls, so a split view keeps the
/// paired plain-Markdown editor in step.
pub struct Scrolled;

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

pub struct RenderedEditor<B: Hooks> {
    backend: Rc<B>,
    editor: Entity<DocumentEditor<B>>,
    /// The document's text as last read from or written to the source
    /// editor (or updated via live `preview_text`).
    text: String,
    /// Last value observed from `self.editor`'s body, so an unchanged initial
    /// empty read doesn't overwrite a live `preview_text` update in split view.
    last_source_text: String,
    blocks: Vec<Block>,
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
    /// Cross-line document selection `(anchor_byte, head_byte)` in non-Neovim
    /// mode (Shift+Up/Down/Left/Right across lines, or Ctrl/Cmd+A).
    doc_selection: Option<(usize, usize)>,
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
    /// When true, the next paint of the active line scrolls the viewport so
    /// the caret stays visible.
    scroll_to_caret: Rc<Cell<bool>>,
    /// The block a document dragged over the editor is over.
    drag_block: Option<usize>,
    /// The ranges comments are on, in characters of the document, and
    /// plugins' decorations of the block being edited.
    marks: Vec<super::comments::Mark>,
    plugin_marks: Vec<gpui_kit::component::input::TextDecoration>,
    /// Others' carets in the block being edited, drawn as bars.
    caret_marks: Vec<presence::CaretMark>,
    /// The text of each rendered block as its Markdown view holds it, so
    /// that comments are marked in it.
    block_texts: HashMap<usize, BlockText>,
    /// When true, renders the document with identical layout and typography as
    /// Live Preview without allowing inline edits (Reading / View mode).
    read_only: bool,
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
        let focus = cx.focus_handle();
        let input_focus = input.focus_handle(cx);
        editor.update(cx, |editor, _| {
            editor.set_nvim_external_focus(Some((focus.clone(), input_focus)));
        });
        let subscriptions = vec![
            cx.subscribe_in(&input, window, |this, _, event, window, cx| {
                if let gpui_kit::component::input::InputEvent::Change = event {
                    this.input_changed(window, cx);
                    if this.remote_waiting && !this.input.read(cx).is_composing() {
                        this.sync_from_source(window, cx);
                    }
                }
            }),
            cx.observe_in(&body, window, |this, _, window, cx| {
                this.sync_from_source(window, cx)
            }),
            cx.subscribe_in(
                &editor,
                window,
                |this, _, event: &EditorEvent, window, cx| {
                    if matches!(event, EditorEvent::NvimStateChanged) {
                        this.sync_nvim_state(window, cx);
                    }
                },
            ),
            // The caret moves without changing the text.
            cx.observe(&input, |_, _, cx| cx.notify()),
        ];
        let blocks = split(&text);
        let units = split_live_units_with(&text, B::renders_block);
        let mut editor_view = Self {
            backend,
            editor,
            last_source_text: text.clone(),
            text,
            blocks,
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
            pending_click: Rc::new(Cell::new(None)),
            hovered_link_url: Rc::new(std::cell::RefCell::new(None)),
            pending_link_click: Rc::new(std::cell::RefCell::new(None)),
            workspace_docs: Rc::new(std::cell::RefCell::new(HashMap::new())),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            scroll_to_caret: Rc::new(Cell::new(false)),
            drag_block: None,
            marks: Vec::new(),
            plugin_marks: Vec::new(),
            caret_marks: Vec::new(),
            block_texts: HashMap::new(),
            read_only: false,
            scroll: ScrollHandle::new(),
            focus,
            _subscriptions: subscriptions,
        };
        editor_view.refresh_attachments(window, cx);
        editor_view.refresh_workspace_docs(window, cx);
        if editor_view.text.trim().is_empty() {
            editor_view.edit_range(0..editor_view.text.len(), false, window, cx);
        } else if editor_view.editor.read(cx).nvim_ready() {
            editor_view.sync_nvim_state(window, cx);
        }
        editor_view
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn blocks(&self) -> &[Block] {
        &self.blocks
    }

    pub fn units(&self) -> &[LiveUnit] {
        &self.units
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
                if this.attachments != map {
                    this.attachments = map.clone();
                    for view in this.views.values() {
                        B::set_markdown_document(view, resource, cx);
                        B::set_markdown_attachments(view, map.clone(), cx);
                    }
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn set_text_local(&mut self, text: String) {
        self.text = text;
        self.blocks = split(&self.text);
        self.units = split_live_units_with(&self.text, B::renders_block);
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

    /// Renders a GFM table with cell-level inline editing (identical visuals in
    /// Rendered editing and read-only View mode).
    fn render_table_unit(
        &self,
        index: usize,
        unit: &LiveUnit,
        table: &ParsedTable,
        row_selected: bool,
        visual_bg: Hsla,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let editable = !self.read_only && self.editor.read(cx).editable();
        let active_cell = self
            .active_table
            .as_ref()
            .filter(|c| c.table_range == unit.range)
            .map(|c| (c.row, c.col));
        let (fs, lh, _) = unit_typography(ActiveBlockStyle::Body);
        let border_color = cx.theme().border;
        let header_bg = cx.theme().muted.opacity(0.45);
        let active_bg = cx.theme().primary.opacity(0.08);
        let active_ring = cx.theme().primary.opacity(0.7);
        let radius = cx.theme().radius;
        let rows_count = table.row_count();
        let cols_count = table.col_count();

        let mut grid = v_flex()
            .w_full()
            .min_w_0()
            .rounded(radius)
            .border_1()
            .border_color(border_color);

        for r in 0..rows_count {
            let is_header = r == 0;
            let row_menu_open = self.table_menu
                == Some(TableGrabMenu::Row {
                    unit_index: index,
                    row: r,
                });
            let mut row_el = h_flex()
                .group("rendered-table-row")
                .relative()
                .w_full()
                .items_stretch()
                .when(is_header, |this| this.bg(header_bg).rounded_t(radius))
                .when(r + 1 < rows_count, |this| {
                    this.border_b_1().border_color(border_color)
                });
            if editable && !is_header {
                let row_handle_id = ElementId::NamedInteger(
                    "table-row-grab".into(),
                    ((index as u64) << 16) | (r as u64),
                );
                row_el = row_el.child(
                    div()
                        .id(row_handle_id)
                        .test_support()
                        .absolute()
                        .left(px(-20.))
                        .top_0()
                        .bottom_0()
                        .w(px(20.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_grab()
                        .text_color(if row_menu_open {
                            cx.theme().primary
                        } else {
                            transparent_black()
                        })
                        .when(!row_menu_open, |s| {
                            s.group_hover("rendered-table-row", |s| {
                                s.text_color(cx.theme().muted_foreground)
                            })
                        })
                        .when(row_menu_open, |s| s.bg(cx.theme().muted.opacity(0.6)))
                        .rounded(px(4.))
                        .hover(|s| {
                            s.text_color(cx.theme().foreground)
                                .bg(cx.theme().muted.opacity(0.6))
                        })
                        .on_drag(
                            DraggedTableRow {
                                unit_index: index,
                                row: r,
                            },
                            |_, _, _, cx| cx.new(|_| DragGhost),
                        )
                        .on_drop(
                            cx.listener(move |this, drag: &DraggedTableRow, window, cx| {
                                if drag.unit_index == index {
                                    this.table_move_row(index, drag.row, r, window, cx);
                                }
                            }),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle_table_menu(
                                TableGrabMenu::Row {
                                    unit_index: index,
                                    row: r,
                                },
                                cx,
                            );
                        }))
                        .child(
                            gpui_kit::component::Icon::new(
                                gpui_kit::assets::IconName::EllipsisVertical,
                            )
                            .size(px(12.)),
                        ),
                );
            }
            for c in 0..cols_count {
                let align = table.alignments.get(c).copied().unwrap_or(TableAlign::None);
                let is_active = active_cell == Some((r, c));
                let cell_id = ElementId::NamedInteger(
                    "rendered-table-cell".into(),
                    ((index as u64) << 16) | ((r as u64) << 8) | (c as u64),
                );
                let cell_weight = if is_header {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                };
                let mut cell_box = div()
                    .id(cell_id.clone())
                    .test_support()
                    .flex_1()
                    .min_w_0()
                    .px_3()
                    .py_1()
                    .min_h(lh)
                    .text_size(fs)
                    .line_height(lh)
                    .font_weight(cell_weight)
                    .text_color(cx.theme().foreground)
                    .when(c + 1 < cols_count, |this| {
                        this.border_r_1().border_color(border_color)
                    })
                    .when(is_active, |this| {
                        this.bg(active_bg).border_1().border_color(active_ring)
                    });
                cell_box = match align {
                    TableAlign::Center => cell_box.text_center(),
                    TableAlign::Right => cell_box.text_right(),
                    TableAlign::None | TableAlign::Left => cell_box.text_left(),
                };
                if is_active {
                    self.input.update(cx, |input, _| {
                        input.set_editor_paddings(Edges::default());
                    });
                    let scroll_to_caret = self.scroll_to_caret.clone();
                    let scroll_for_caret = self.scroll.clone();
                    let table_scroller = canvas(
                        |_, _, _| {},
                        move |bounds, _, window, _| {
                            if scroll_to_caret.get() {
                                let viewport = scroll_for_caret.bounds();
                                if viewport.size.height <= px(1.) {
                                    window.refresh();
                                } else {
                                    scroll_to_caret.set(false);
                                    let margin = px(48.).min(viewport.size.height / 3.);
                                    let offset = scroll_for_caret.offset();
                                    let max_y = scroll_for_caret.max_offset().y;
                                    let mut next_y = offset.y;
                                    if bounds.bottom() + margin > viewport.bottom() {
                                        next_y -= (bounds.bottom() + margin) - viewport.bottom();
                                    } else if bounds.top() - margin < viewport.top() {
                                        next_y += viewport.top() - (bounds.top() - margin);
                                    }
                                    let clamped_y = next_y.clamp(-max_y, px(0.));
                                    if (f32::from(clamped_y) - f32::from(offset.y)).abs() > 0.5 {
                                        scroll_for_caret.set_offset(point(offset.x, clamped_y));
                                        window.refresh();
                                    }
                                }
                            }
                        },
                    )
                    .absolute()
                    .inset_0();
                    cell_box = cell_box.child(
                        div()
                            .id("rendered-table-input")
                            .test_support()
                            .relative()
                            .w_full()
                            .min_h(lh)
                            .child(gpui_kit::base::input::Textarea::new(&self.input))
                            .child(table_scroller),
                    );
                } else {
                    let raw = table.cell(r, c);
                    let display = raw.replace("<br>", "\n").replace("<br/>", "\n");
                    cell_box = cell_box
                        .when(editable, |this| {
                            this.cursor_text()
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.edit_table_cell(index, r, c, window, cx);
                                }))
                        })
                        .when(!display.is_empty(), |this| {
                            this.child(self.render_inline_for_unit(
                                ElementId::NamedInteger(
                                    "rendered-table-inline".into(),
                                    ((index as u64) << 16) | ((r as u64) << 8) | (c as u64),
                                ),
                                &display,
                                false,
                                cx,
                            ))
                        });
                }
                row_el = row_el.child(cell_box);
            }
            grid = grid.child(row_el);
        }

        // Top hover bar: one Grab handle per column (drag to reorder, click for menu).
        let col_handles = editable.then(|| {
            let mut bar = h_flex()
                .absolute()
                .top(px(-18.))
                .left_0()
                .right_0()
                .h(px(18.))
                .items_center();
            for c in 0..cols_count {
                let col_menu_open = self.table_menu
                    == Some(TableGrabMenu::Col {
                        unit_index: index,
                        col: c,
                    });
                let col_handle_id = ElementId::NamedInteger(
                    "table-col-grab".into(),
                    ((index as u64) << 16) | (c as u64),
                );
                bar = bar.child(
                    div()
                        .id(col_handle_id)
                        .test_support()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_grab()
                        .rounded(px(4.))
                        .text_xs()
                        .text_color(if col_menu_open {
                            cx.theme().primary
                        } else {
                            transparent_black()
                        })
                        .when(!col_menu_open, |s| {
                            s.group_hover("rendered-table", |s| {
                                s.text_color(cx.theme().muted_foreground)
                            })
                        })
                        .when(col_menu_open, |s| s.bg(cx.theme().muted.opacity(0.6)))
                        .hover(|s| {
                            s.text_color(cx.theme().foreground)
                                .bg(cx.theme().muted.opacity(0.6))
                        })
                        .on_drag(
                            DraggedTableCol {
                                unit_index: index,
                                col: c,
                            },
                            |_, _, _, cx| cx.new(|_| DragGhost),
                        )
                        .on_drop(
                            cx.listener(move |this, drag: &DraggedTableCol, window, cx| {
                                if drag.unit_index == index {
                                    this.table_move_col(index, drag.col, c, window, cx);
                                }
                            }),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle_table_menu(
                                TableGrabMenu::Col {
                                    unit_index: index,
                                    col: c,
                                },
                                cx,
                            );
                        }))
                        .child(
                            gpui_kit::component::Icon::new(gpui_kit::assets::IconName::Ellipsis)
                                .size(px(12.)),
                        ),
                );
            }
            bar
        });

        // Floating Grab menu opened by clicking a column or row handle.
        let grab_menu = editable
            .then(|| self.table_menu.clone())
            .flatten()
            .and_then(|menu| {
                let item = |id: &'static str, label: SharedString, danger: bool| {
                    div()
                        .id(ElementId::NamedInteger(id.into(), index as u64))
                        .test_support()
                        .px_2()
                        .py_1()
                        .rounded(px(4.))
                        .text_xs()
                        .cursor_pointer()
                        .text_color(if danger {
                            cx.theme().danger
                        } else {
                            cx.theme().foreground
                        })
                        .hover(|s| s.bg(cx.theme().muted.opacity(0.6)))
                        .child(label)
                };
                match menu {
                    TableGrabMenu::Col { unit_index, col: c }
                        if unit_index == index && c < cols_count =>
                    {
                        let current_align =
                            table.alignments.get(c).copied().unwrap_or(TableAlign::None);
                        Some(
                            v_flex()
                                .id(ElementId::NamedInteger(
                                    "table-col-menu".into(),
                                    index as u64,
                                ))
                                .test_support()
                                .absolute()
                                .top(px(2.))
                                .right_0()
                                .min_w(px(150.))
                                .p_1()
                                .gap(px(2.))
                                .rounded(radius)
                                .bg(cx.theme().popover)
                                .border_1()
                                .border_color(border_color)
                                .shadow_md()
                                .child(
                                    item(
                                        "table-menu-insert-col-left",
                                        tr("table.insert_col_left"),
                                        false,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            this.table_insert_col_at(index, c, window, cx);
                                        },
                                    )),
                                )
                                .child(
                                    item(
                                        "table-menu-insert-col-right",
                                        tr("table.insert_col_right"),
                                        false,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            this.table_insert_col_at(index, c + 1, window, cx);
                                        },
                                    )),
                                )
                                .when(c > 0, |this| {
                                    this.child(
                                        item(
                                            "table-menu-move-col-left",
                                            tr("table.move_col_left"),
                                            false,
                                        )
                                        .on_click(
                                            cx.listener(move |this, _, window, cx| {
                                                this.table_move_col(index, c, c - 1, window, cx);
                                            }),
                                        ),
                                    )
                                })
                                .when(c + 1 < cols_count, |this| {
                                    this.child(
                                        item(
                                            "table-menu-move-col-right",
                                            tr("table.move_col_right"),
                                            false,
                                        )
                                        .on_click(
                                            cx.listener(move |this, _, window, cx| {
                                                this.table_move_col(index, c, c + 1, window, cx);
                                            }),
                                        ),
                                    )
                                })
                                .child(
                                    h_flex()
                                        .pt_1()
                                        .gap_1()
                                        .border_t_1()
                                        .border_color(border_color)
                                        .child(
                                            item("table-align-left", tr("table.align.left"), false)
                                                .when(
                                                    matches!(current_align, TableAlign::Left),
                                                    |s| s.text_color(cx.theme().primary),
                                                )
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        this.table_set_align(
                                                            index,
                                                            c,
                                                            TableAlign::Left,
                                                            window,
                                                            cx,
                                                        );
                                                    },
                                                )),
                                        )
                                        .child(
                                            item(
                                                "table-align-center",
                                                tr("table.align.center"),
                                                false,
                                            )
                                            .when(
                                                matches!(current_align, TableAlign::Center),
                                                |s| s.text_color(cx.theme().primary),
                                            )
                                            .on_click(
                                                cx.listener(move |this, _, window, cx| {
                                                    this.table_set_align(
                                                        index,
                                                        c,
                                                        TableAlign::Center,
                                                        window,
                                                        cx,
                                                    );
                                                }),
                                            ),
                                        )
                                        .child(
                                            item(
                                                "table-align-right",
                                                tr("table.align.right"),
                                                false,
                                            )
                                            .when(matches!(current_align, TableAlign::Right), |s| {
                                                s.text_color(cx.theme().primary)
                                            })
                                            .on_click(
                                                cx.listener(move |this, _, window, cx| {
                                                    this.table_set_align(
                                                        index,
                                                        c,
                                                        TableAlign::Right,
                                                        window,
                                                        cx,
                                                    );
                                                }),
                                            ),
                                        ),
                                )
                                .when(cols_count > 1, |this| {
                                    this.child(
                                        item("table-del-col", tr("table.delete_col"), true)
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.table_delete_col(index, c, window, cx);
                                            })),
                                    )
                                }),
                        )
                    }
                    TableGrabMenu::Row { unit_index, row: r }
                        if unit_index == index && r > 0 && r < rows_count =>
                    {
                        Some(
                            v_flex()
                                .id(ElementId::NamedInteger(
                                    "table-row-menu".into(),
                                    index as u64,
                                ))
                                .test_support()
                                .absolute()
                                .top(px(2.))
                                .left_0()
                                .min_w(px(150.))
                                .p_1()
                                .gap(px(2.))
                                .rounded(radius)
                                .bg(cx.theme().popover)
                                .border_1()
                                .border_color(border_color)
                                .shadow_md()
                                .child(
                                    item(
                                        "table-menu-insert-row-above",
                                        tr("table.insert_row_above"),
                                        false,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            this.table_insert_row_at(index, r - 1, window, cx);
                                        },
                                    )),
                                )
                                .child(
                                    item(
                                        "table-menu-insert-row-below",
                                        tr("table.insert_row_below"),
                                        false,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            this.table_insert_row_at(index, r, window, cx);
                                        },
                                    )),
                                )
                                .when(r > 1, |this| {
                                    this.child(
                                        item(
                                            "table-menu-move-row-up",
                                            tr("table.move_row_up"),
                                            false,
                                        )
                                        .on_click(
                                            cx.listener(move |this, _, window, cx| {
                                                this.table_move_row(index, r, r - 1, window, cx);
                                            }),
                                        ),
                                    )
                                })
                                .when(r + 1 < rows_count, |this| {
                                    this.child(
                                        item(
                                            "table-menu-move-row-down",
                                            tr("table.move_row_down"),
                                            false,
                                        )
                                        .on_click(
                                            cx.listener(move |this, _, window, cx| {
                                                this.table_move_row(index, r, r + 1, window, cx);
                                            }),
                                        ),
                                    )
                                })
                                .child(
                                    item("table-del-row", tr("table.delete_row"), true).on_click(
                                        cx.listener(move |this, _, window, cx| {
                                            this.table_delete_row(index, r, window, cx);
                                        }),
                                    ),
                                ),
                        )
                    }
                    _ => None,
                }
            });

        // Right-edge hover `+` (append column) & bottom-edge hover `+` (append row).
        let right_add = editable.then(|| {
            div()
                .id(ElementId::NamedInteger(
                    "table-add-col".into(),
                    index as u64,
                ))
                .test_support()
                .absolute()
                .right(px(-22.))
                .top_0()
                .bottom_0()
                .w(px(20.))
                .rounded(radius)
                .flex()
                .items_center()
                .justify_center()
                .text_xs()
                .text_color(transparent_black())
                .group_hover("rendered-table", |s| {
                    s.text_color(cx.theme().muted_foreground)
                })
                .cursor_pointer()
                .hover(|s| {
                    s.bg(cx.theme().muted.opacity(0.5))
                        .text_color(cx.theme().foreground)
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.table_add_col(index, window, cx);
                }))
                .child("+")
        });
        let bottom_add = editable.then(|| {
            div()
                .id(ElementId::NamedInteger(
                    "table-add-row".into(),
                    index as u64,
                ))
                .test_support()
                .absolute()
                .bottom(px(-22.))
                .left_0()
                .right_0()
                .h(px(20.))
                .rounded(radius)
                .flex()
                .items_center()
                .justify_center()
                .text_xs()
                .text_color(transparent_black())
                .group_hover("rendered-table", |s| {
                    s.text_color(cx.theme().muted_foreground)
                })
                .cursor_pointer()
                .hover(|s| {
                    s.bg(cx.theme().muted.opacity(0.5))
                        .text_color(cx.theme().foreground)
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.table_add_row(index, window, cx);
                }))
                .child("+")
        });

        let body = div()
            .group("rendered-table")
            .relative()
            .flex_1()
            .min_w_0()
            .child(grid)
            .children(col_handles)
            .children(right_add)
            .children(bottom_add)
            .children(grab_menu);

        h_flex()
            .id(ElementId::NamedInteger(
                "rendered-block".into(),
                index as u64,
            ))
            .group("rendered-unit")
            .test_support()
            .w_full()
            .items_start()
            .pl_2()
            .py_2()
            .border_l_2()
            .border_color(transparent_black())
            .when(row_selected, |this| this.bg(visual_bg))
            .on_drag_move(cx.listener(
                move |this, event: &DragMoveEvent<super::dragging::DraggedItem>, _, _| {
                    if event.bounds.contains(&event.event.position) {
                        this.drag_block = Some(index);
                    }
                },
            ))
            .child(body)
            .into_any_element()
    }

    /// Highlights every normal fenced code block once per frame so per-line
    /// rendering does not re-parse the block for every line.
    fn compute_code_block_highlights(&self, cx: &App) -> CodeBlockHighlights {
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
        out
    }

    pub fn set_read_only(&mut self, read_only: bool, cx: &mut Context<Self>) {
        if self.read_only == read_only {
            return;
        }
        self.read_only = read_only;
        if read_only {
            self.clear_editing(cx);
        } else {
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
        self.doc_selection = None;
        self.pending_click.set(None);
        cx.notify();
    }

    /// Records the current document text and caret position before a local
    /// mutation so Ctrl/Cmd+Z can undo across line boundaries.
    fn record_undo(&mut self, caret_doc: usize) {
        const MAX_UNDO: usize = 100;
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

    pub fn active_table_cell(&self) -> Option<(usize, usize)> {
        self.active_table.as_ref().map(|c| (c.row, c.col))
    }

    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    /// Updates displayed text directly for a read-only view (e.g. the view pane
    /// of a split view following live edits in the source pane).
    pub fn preview_text(&mut self, text: String, cx: &mut Context<Self>) {
        if self.read_only && self.text != text {
            self.set_text_local(text);
            cx.notify();
        }
    }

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

    /// Whether focus is in the rendered editor or its active block input.
    pub fn is_focused(&self, window: &Window, cx: &App) -> bool {
        self.focus.is_focused(window) || self.input.focus_handle(cx).is_focused(window)
    }

    /// Whether focus is specifically in the active block's `TextareaState`.
    pub fn is_input_focused(&self, window: &Window, cx: &App) -> bool {
        self.input.focus_handle(cx).is_focused(window)
    }

    /// Handles rendered-editing keystrokes (cross-line cursor navigation,
    /// selection, block merging, table navigation, and formatting shortcuts)
    /// before GPUI key bindings run. Returns `true` when handled.
    pub fn intercept_keystroke(
        &mut self,
        keystroke: &Keystroke,
        nvim_enabled: bool,
        nvim_claims_ctrl: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.read_only {
            return false;
        }
        let plain = keystroke.modifiers == Modifiers::default();
        // Cross-line selection handling in Rendered mode (when Neovim is off).
        if !nvim_enabled && self.is_focused(window, cx) {
            let shift_only = keystroke.modifiers.shift
                && !keystroke.modifiers.control
                && !keystroke.modifiers.alt
                && !keystroke.modifiers.platform;
            let secondary = keystroke.modifiers.secondary(cx)
                && !keystroke.modifiers.alt
                && !keystroke.modifiers.shift;
            if secondary && keystroke.key == "a" {
                return self.select_all(window, cx);
            }
            if shift_only {
                match keystroke.key.as_str() {
                    "up" | "down" => {
                        let up = keystroke.key == "up";
                        if self.extend_selection_vertical(up, window, cx) {
                            return true;
                        }
                    }
                    "left" | "right" => {
                        let left = keystroke.key == "left";
                        if self.extend_selection_horizontal(left, window, cx) {
                            return true;
                        }
                    }
                    _ => {}
                }
            }
            if self.has_doc_selection() {
                if secondary {
                    match keystroke.key.as_str() {
                        "c" => return self.copy_doc_selection(cx),
                        "x" => return self.replace_doc_selection("", true, window, cx),
                        _ => {}
                    }
                }
                match (plain, keystroke.key.as_str()) {
                    (true, "backspace" | "delete") => {
                        return self.replace_doc_selection("", false, window, cx);
                    }
                    (true, "up" | "left") => {
                        return self.collapse_doc_selection(true, window, cx);
                    }
                    (true, "down" | "right") => {
                        return self.collapse_doc_selection(false, window, cx);
                    }
                    (true, "escape") => {
                        self.stop_editing(window, cx);
                        return true;
                    }
                    (true, "enter") => {
                        return self.replace_doc_selection("\n", false, window, cx);
                    }
                    _ => {
                        if !keystroke.modifiers.control
                            && !keystroke.modifiers.alt
                            && !keystroke.modifiers.platform
                            && let Some(ch) = keystroke.key_char.as_deref()
                            && !ch.is_empty()
                            && !ch.chars().all(char::is_control)
                        {
                            return self.replace_doc_selection(ch, false, window, cx);
                        }
                    }
                }
            }
        }
        // Enter starts editing a document drawn rendered (when Neovim is off).
        if !nvim_enabled && plain && keystroke.key == "enter" && self.focus.is_focused(window) {
            self.resume(window, cx);
            return true;
        }
        if self.input.focus_handle(cx).is_focused(window) {
            let secondary = keystroke.modifiers.secondary(cx) && !keystroke.modifiers.alt;
            if secondary && !nvim_claims_ctrl {
                let marker = match (keystroke.modifiers.shift, keystroke.key.as_str()) {
                    (false, "b") => Some("**"),
                    (false, "i") => Some("*"),
                    (false, "`") => Some("`"),
                    (true, "x") => Some("~~"),
                    _ => None,
                };
                if let Some(marker) = marker {
                    return self.toggle_format(marker, window, cx);
                }
            }
            let allow_block_nav = !nvim_enabled || self.editor.read(cx).nvim_is_insert();
            if allow_block_nav {
                let shift_only = keystroke.modifiers.shift
                    && !keystroke.modifiers.control
                    && !keystroke.modifiers.alt
                    && !keystroke.modifiers.platform;
                if (plain || shift_only)
                    && keystroke.key == "tab"
                    && self.table_tab(shift_only, window, cx)
                {
                    return true;
                }
                if (plain || shift_only)
                    && keystroke.key == "enter"
                    && self.table_enter(shift_only, window, cx)
                {
                    return true;
                }
                match (plain, keystroke.key.as_str()) {
                    (true, "up" | "down") => {
                        let up = keystroke.key == "up";
                        return self.navigate(up, window, cx);
                    }
                    (true, "left" | "right") => {
                        let left = keystroke.key == "left";
                        return self.navigate_horizontal(left, window, cx);
                    }
                    (true, "backspace") => return self.merge_backward(window, cx),
                    (true, "delete") => return self.merge_forward(window, cx),
                    (true, "escape") if !nvim_enabled => {
                        self.stop_editing(window, cx);
                        return true;
                    }
                    _ => {}
                }
            }
        }
        false
    }

    /// Forwards keystrokes to the document's Neovim runtime when Neovim mode
    /// is enabled.
    fn handle_nvim_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .editor
            .read(cx)
            .title_input()
            .focus_handle(cx)
            .is_focused(window)
        {
            return;
        }
        if !self.editor.read(cx).nvim_active() {
            return;
        }
        let composing = self.input.read(cx).is_composing();
        if self.editor.read(cx).nvim_is_insert()
            && let Some(active) = &self.active
        {
            let doc_cursor = active.start + self.input.read(cx).cursor().min(active.len());
            self.editor.update(cx, |editor, cx| {
                editor.sync_body_cursor_offset(doc_cursor, window, cx);
            });
        }
        self.editor.update(cx, |editor, cx| {
            editor.forward_nvim_key(event, composing, window, cx);
        });
    }

    /// Synchronizes the active block, caret, focus, and Visual/block-cursor
    /// decorations with Neovim's latest state.
    fn sync_nvim_state(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (ready, mode, line, col) = {
            let ed = self.editor.read(cx);
            let st = ed.nvim_state();
            (ed.nvim_ready(), st.mode, st.line, st.col)
        };
        if !ready {
            self.decorate(cx);
            cx.notify();
            return;
        }
        // Pull any text change emitted by Neovim into our local mirror first.
        let current = self.editor.read(cx).body().read(cx).value().to_string();
        if current != self.text && !self.input.read(cx).is_composing() {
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
                    (Some(cell), Some((range, rows, cols)))
                        if cell.row < rows && cell.col < cols =>
                    {
                        cell.table_range = range;
                    }
                    _ => {
                        self.active_table = None;
                        self.table_menu = None;
                    }
                }
            }
            if super::preview::embeds_attachment(&self.text) {
                self.refresh_attachments(window, cx);
            }
        }
        let doc_offset = super::nvim::nvim_pos_to_byte_offset(&self.text, line, col);
        let target_range = self
            .units
            .iter()
            .enumerate()
            .find(|(_, u)| doc_offset >= u.range.start && doc_offset <= u.range.end)
            .map(|(idx, u)| {
                self.last_block = idx;
                u.range.clone()
            })
            .unwrap_or(doc_offset..doc_offset);
        let local_caret = doc_offset.saturating_sub(target_range.start);
        let source = self.text[target_range.clone()].to_owned();
        let is_insert = matches!(
            mode,
            super::nvim::NvimMode::Insert | super::nvim::NvimMode::Replace
        );
        let source_focused = self
            .editor
            .read(cx)
            .body()
            .focus_handle(cx)
            .is_focused(window)
            || self.editor.focus_handle(cx).is_focused(window);
        let was_focused = !source_focused && self.is_focused(window, cx);

        let range_changed = self.active.as_ref() != Some(&target_range);
        self.active = Some(target_range);
        if range_changed {
            self.scroll_to_caret.set(true);
        }
        if !self.input.read(cx).is_composing() {
            let needs_value = self.input.read(cx).value().as_ref() != source.as_str();
            let needs_cursor =
                needs_value || !is_insert || self.input.read(cx).cursor() != local_caret;
            if needs_value || needs_cursor {
                self.input.update(cx, |input, cx| {
                    if needs_value {
                        input.set_value(source.clone(), window, cx);
                    }
                    let (l, c) = line_and_column(&source, boundary(&source, local_caret));
                    input.set_cursor_position(Position::new(l, c), window, cx);
                });
            }
        }
        if was_focused {
            if is_insert {
                if !self.input.focus_handle(cx).is_focused(window) {
                    self.input.update(cx, |input, cx| input.focus(window, cx));
                }
            } else if !self.focus.is_focused(window) {
                window.focus(&self.focus, cx);
            }
        }
        self.decorate(cx);
        cx.notify();
    }

    /// Jumps to a heading (`# Heading`) within the current document.
    fn jump_to_heading(&mut self, heading: &str, window: &mut Window, cx: &mut Context<Self>) {
        let wanted = heading.trim().to_ascii_lowercase();
        if let Some(index) = self.units.iter().position(|u| {
            matches!(u.kind, LiveUnitKind::Heading(_))
                && self.text[u.range.clone()]
                    .trim_start()
                    .trim_start_matches('#')
                    .trim()
                    .to_ascii_lowercase()
                    == wanted
        }) {
            if self.read_only {
                let frac = index as f32 / self.units.len().max(1) as f32;
                self.set_scroll_fraction(frac, cx);
            } else {
                self.edit_unit(index, false, window, cx);
            }
        }
    }

    /// Jumps to a line carrying a trailing `^block-id` within the current document.
    fn jump_to_block_id(&mut self, block_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.units.iter().position(|u| {
            super::rendered_markdown::split_trailing_block_id(&self.text[u.range.clone()]).1
                == Some(block_id)
        }) {
            if self.read_only {
                let frac = index as f32 / self.units.len().max(1) as f32;
                self.set_scroll_fraction(frac, cx);
            } else {
                self.edit_unit(index, false, window, cx);
            }
        }
    }

    /// Loads an embedded note (`![[target#heading]]` / `![[target#^block]]`)
    /// from the workspace backend once and caches its rendered excerpt.
    fn ensure_embed_loaded(
        &mut self,
        cache_key: String,
        embed: &refmd_markdown::references::Embed,
        workspace: super::model::ItemId,
        cx: &mut Context<Self>,
    ) {
        if self.embed_cache.contains_key(&cache_key) {
            return;
        }
        self.embed_cache
            .insert(cache_key.clone(), EmbedCacheEntry::Loading);
        let backend = self.backend.clone();
        let self_doc = self.editor.read(cx).resource();
        let target_lower = embed.target.trim().to_ascii_lowercase();
        let heading_filter = embed.heading.clone();
        let block_filter = embed.block_id.clone();
        cx.spawn(async move |this, cx| {
            let docs = backend.documents(workspace).await.ok().unwrap_or_default();
            let matched = docs.into_iter().find(|doc| {
                doc.trashed.is_none()
                    && doc.resource != self_doc
                    && doc.title.trim().to_ascii_lowercase() == target_lower
            });
            let entry = match matched {
                Some(doc) => match backend.document_text(workspace, doc.resource).await {
                    Ok(body) => {
                        let lines = extract_embed_excerpt(
                            &body,
                            heading_filter.as_deref(),
                            block_filter.as_deref(),
                        );
                        EmbedCacheEntry::Ready { lines }
                    }
                    Err(_) => EmbedCacheEntry::Missing,
                },
                None => EmbedCacheEntry::Missing,
            };
            let _ = this.update(cx, |this, cx| {
                this.embed_cache.insert(cache_key, entry);
                cx.notify();
            });
        })
        .detach();
    }

    /// Jumps to a footnote definition (`[^id]: ...`) within the current document.
    fn jump_to_footnote(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.units.iter().position(
            |u| matches!(&u.kind, LiveUnitKind::FootnoteDef { id: def_id, .. } if def_id == id),
        ) {
            if self.read_only {
                let frac = index as f32 / self.units.len().max(1) as f32;
                self.set_scroll_fraction(frac, cx);
            } else {
                self.edit_unit(index, false, window, cx);
            }
        }
    }

    fn toggle_fold(&mut self, start: usize, cx: &mut Context<Self>) {
        if !self.folded_starts.remove(&start) {
            self.folded_starts.insert(start);
        }
        cx.notify();
    }

    fn toggle_callout_fold(
        &mut self,
        start: usize,
        default_collapsed: bool,
        cx: &mut Context<Self>,
    ) {
        let current = self
            .callout_collapsed
            .get(&start)
            .copied()
            .unwrap_or(default_collapsed);
        self.callout_collapsed.insert(start, !current);
        cx.notify();
    }

    /// Shows the carets of others.
    pub fn set_carets(&mut self, carets: Vec<Caret>, cx: &mut Context<Self>) {
        if carets != self.carets {
            self.carets = carets;
            self.decorate(cx);
            cx.notify();
        }
    }

    /// This device's selection as character offsets of the document, while a
    /// block is edited or a cross-line selection is active.
    pub fn selection(&self, cx: &App) -> Option<(usize, usize)> {
        if let Some((anchor, head)) = self.doc_selection {
            let a = anchor.min(self.text.len());
            let h = head.min(self.text.len());
            return Some((
                presence::char_offset(&self.text, a),
                presence::char_offset(&self.text, h),
            ));
        }
        let active = self.active.as_ref()?;
        let input = self.input.read(cx);
        let value = input.value();
        let range = input.selected_range();
        let cursor = input.cursor();
        let anchor = if cursor == range.start {
            range.end
        } else {
            range.start
        };
        let start = presence::char_offset(&self.text, active.start);
        Some((
            start + presence::char_offset(&value, anchor),
            start + presence::char_offset(&value, cursor),
        ))
    }

    pub fn has_doc_selection(&self) -> bool {
        self.doc_selection.is_some()
    }

    pub fn doc_selection_range(&self) -> Option<Range<usize>> {
        self.doc_selection.map(|(a, h)| a.min(h)..a.max(h))
    }

    /// Selects the entire document (Ctrl/Cmd+A) in Rendered mode.
    pub fn select_all(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.text.is_empty() {
            return false;
        }
        self.doc_selection = Some((0, self.text.len()));
        self.active = None;
        window.focus(&self.focus, cx);
        cx.notify();
        true
    }

    /// Extends selection across lines with Shift+Up or Shift+Down.
    pub fn extend_selection_vertical(
        &mut self,
        up: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let (anchor, head) = if let Some((a, h)) = self.doc_selection {
            (a, h)
        } else {
            let Some(active) = self.active.clone() else {
                return false;
            };
            let (value, range, cursor, composing) = {
                let input = self.input.read(cx);
                (
                    input.value().to_string(),
                    input.selected_range(),
                    input.cursor(),
                    input.is_composing(),
                )
            };
            if composing {
                return false;
            }
            let cursor = cursor.min(value.len());
            let at_edge = if up {
                !value[..cursor].contains('\n')
            } else {
                !value[cursor..].contains('\n')
            };
            if !at_edge {
                return false;
            }
            let local_anchor = if cursor == range.start {
                range.end
            } else {
                range.start
            };
            let col_chars = if up {
                value[..cursor].chars().count()
            } else {
                let line_start = value[..cursor].rfind('\n').map_or(0, |i| i + 1);
                value[line_start..cursor].chars().count()
            };
            self.preferred_col = Some(col_chars);
            (active.start + local_anchor, active.start + cursor)
        };

        let head = head.min(self.text.len());
        let line_start = self.text[..head].rfind('\n').map_or(0, |i| i + 1);
        let col_chars = self
            .preferred_col
            .unwrap_or_else(|| self.text[line_start..head].chars().count());
        let new_head = if up {
            if line_start == 0 {
                0
            } else {
                let prev_end = line_start - 1;
                let prev_start = self.text[..prev_end].rfind('\n').map_or(0, |i| i + 1);
                prev_start + char_col_to_byte(&self.text[prev_start..prev_end], col_chars)
            }
        } else {
            let line_end = self.text[head..]
                .find('\n')
                .map_or(self.text.len(), |i| head + i);
            if line_end >= self.text.len() {
                self.text.len()
            } else {
                let next_start = line_end + 1;
                let next_end = self.text[next_start..]
                    .find('\n')
                    .map_or(self.text.len(), |i| next_start + i);
                next_start + char_col_to_byte(&self.text[next_start..next_end], col_chars)
            }
        };

        self.preferred_col = Some(col_chars);
        self.doc_selection = Some((anchor, new_head));
        self.active = None;
        window.focus(&self.focus, cx);
        cx.notify();
        true
    }

    /// Extends selection across line boundaries with Shift+Left or Shift+Right.
    pub fn extend_selection_horizontal(
        &mut self,
        left: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let (anchor, head) = if let Some((a, h)) = self.doc_selection {
            (a, h)
        } else {
            let Some(active) = self.active.clone() else {
                return false;
            };
            let (len, range, cursor, composing) = {
                let input = self.input.read(cx);
                (
                    input.value().len(),
                    input.selected_range(),
                    input.cursor(),
                    input.is_composing(),
                )
            };
            if composing {
                return false;
            }
            if (left && cursor != 0) || (!left && cursor != len) {
                return false;
            }
            let local_anchor = if cursor == range.start {
                range.end
            } else {
                range.start
            };
            (active.start + local_anchor, active.start + cursor)
        };

        let head = head.min(self.text.len());
        let new_head = if left {
            if head == 0 {
                0
            } else {
                self.text[..head]
                    .char_indices()
                    .next_back()
                    .map_or(0, |(idx, _)| idx)
            }
        } else if head >= self.text.len() {
            self.text.len()
        } else {
            self.text[head..]
                .chars()
                .next()
                .map_or(self.text.len(), |ch| head + ch.len_utf8())
        };

        self.preferred_col = None;
        self.doc_selection = Some((anchor, new_head));
        self.active = None;
        window.focus(&self.focus, cx);
        cx.notify();
        true
    }

    /// Copies the active cross-line selection to the clipboard.
    pub fn copy_doc_selection(&self, cx: &mut Context<Self>) -> bool {
        let Some(range) = self.doc_selection_range() else {
            return false;
        };
        if range.is_empty() {
            return false;
        }
        let selected = self.text[range].to_owned();
        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(selected));
        true
    }

    /// Deletes (or replaces with `replacement`) the active cross-line
    /// selection, syncing the change through `DocumentEditor` (CRDT).
    pub fn replace_doc_selection(
        &mut self,
        replacement: &str,
        copy_first: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(range) = self.doc_selection_range() else {
            return false;
        };
        if copy_first && !range.is_empty() {
            let selected = self.text[range.clone()].to_owned();
            cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(selected));
        }
        self.doc_selection = None;
        if !self.editor.read(cx).editable() {
            cx.notify();
            return true;
        }
        let mut next = String::with_capacity(self.text.len() - range.len() + replacement.len());
        next.push_str(&self.text[..range.start]);
        next.push_str(replacement);
        next.push_str(&self.text[range.end..]);
        let caret_doc = range.start + replacement.len();
        self.set_text_local(next.clone());
        self.editor
            .update(cx, |editor, cx| editor.replace_text(next, window, cx));
        let target_range = self
            .units
            .iter()
            .find(|u| caret_doc >= u.range.start && caret_doc <= u.range.end)
            .map(|u| u.range.clone())
            .unwrap_or(caret_doc..caret_doc);
        let local_caret = caret_doc.saturating_sub(target_range.start);
        self.edit_range_at(target_range, local_caret, window, cx);
        true
    }

    /// Collapses a cross-line selection to its start (`to_start == true`) or
    /// end and resumes single-line editing at that offset.
    pub fn collapse_doc_selection(
        &mut self,
        to_start: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(range) = self.doc_selection_range() else {
            return false;
        };
        self.doc_selection = None;
        let caret_doc = if to_start { range.start } else { range.end };
        let target_range = self
            .units
            .iter()
            .find(|u| caret_doc >= u.range.start && caret_doc <= u.range.end)
            .map(|u| u.range.clone())
            .unwrap_or(caret_doc..caret_doc);
        let local_caret = caret_doc.saturating_sub(target_range.start);
        self.edit_range_at(target_range, local_caret, window, cx);
        true
    }

    /// Edits a block as Markdown, with the caret at its start or end.
    pub fn edit_block(
        &mut self,
        index: usize,
        at_end: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(block) = self.blocks.get(index) else {
            return;
        };
        let range = block.range.clone();
        self.last_block = index;
        self.edit_range(range, at_end, window, cx);
    }

    /// Edits a Live Preview unit as Markdown.
    pub fn edit_unit(
        &mut self,
        index: usize,
        at_end: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(unit) = self.units.get(index) else {
            return;
        };
        let range = unit.range.clone();
        self.last_block = index;
        self.edit_range(range, at_end, window, cx);
    }

    /// Edits a Live Preview unit as Markdown and places the caret near the
    /// window `point` where the user clicked.
    pub fn edit_unit_at_point(
        &mut self,
        index: usize,
        point: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only || !self.editor.read(cx).editable() {
            return;
        }
        let Some(unit) = self.units.get(index) else {
            return;
        };
        let range = unit.range.clone();
        let unit_start = range.start;
        self.last_block = index;
        self.edit_range(range, true, window, cx);
        self.pending_click.set(Some((unit_start, point)));
        let nvim_non_insert =
            self.editor.read(cx).nvim_ready() && !self.editor.read(cx).nvim_is_insert();
        if nvim_non_insert {
            window.focus(&self.focus, cx);
        }
    }

    /// Toggles a task checkbox at an exact document byte range (`[ ]` <-> `[x]`)
    /// directly without entering raw Markdown edit mode.
    fn toggle_task_range(
        &mut self,
        range: Range<usize>,
        checked: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only || !self.editor.read(cx).editable() {
            return;
        }
        if range.end > self.text.len()
            || !self.text.is_char_boundary(range.start)
            || !self.text.is_char_boundary(range.end)
        {
            return;
        }
        let replacement = if checked { "[x]" } else { "[ ]" };
        self.record_undo(range.start);
        let mut next = String::with_capacity(self.text.len());
        next.push_str(&self.text[..range.start]);
        next.push_str(replacement);
        next.push_str(&self.text[range.end..]);
        self.set_text_local(next.clone());
        self.editor
            .update(cx, |editor, cx| editor.replace_text(next, window, cx));
        cx.notify();
    }

    /// Appends a new empty paragraph at the end of the document and starts
    /// editing it, as when clicking the empty canvas below the last block.
    pub fn append_block(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.read_only || !self.editor.read(cx).editable() {
            return;
        }
        if self.text.trim().is_empty() {
            let end = self.text.len();
            self.edit_range(0..end, true, window, cx);
            return;
        }
        let mut next = self.text.clone();
        if next.ends_with("\n\n") {
            // Already has a blank line separator at the end.
        } else if next.ends_with('\n') {
            next.push('\n');
        } else {
            next.push_str("\n\n");
        }
        if next != self.text {
            self.set_text_local(next.clone());
            self.editor
                .update(cx, |editor, cx| editor.replace_text(next, window, cx));
        }
        let end = self.text.len();
        self.last_block = self.units.len().saturating_sub(1);
        self.preferred_col = None;
        self.edit_range(end..end, true, window, cx);
    }

    /// Wraps or unwraps the current selection in the active block with an
    /// inline Markdown delimiter (`**`, `*`, `~~`, `` ` ``).
    pub fn toggle_format(
        &mut self,
        marker: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if (self.active.is_none() && self.active_table.is_none())
            || self.read_only
            || !self.editor.read(cx).editable()
        {
            return false;
        }
        let (value, sel, composing) = {
            let input = self.input.read(cx);
            (
                input.value().to_string(),
                input.selected_range(),
                input.is_composing(),
            )
        };
        if composing {
            return false;
        }
        let (next, next_sel) = toggle_inline_format(&value, sel, marker);
        self.input.update(cx, |input, cx| {
            input.set_value(next, window, cx);
            input.set_selected_range(next_sel, cx);
        });
        self.input_changed(window, cx);
        true
    }

    /// Places the caret where a document dragged over the editor was
    /// dropped, at `point`: in the edited block's text, or at the end of the
    /// block it was over, which is then edited; otherwise the caret stays.
    pub fn place_caret_for_drop(
        &mut self,
        point: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let edited = self.active.as_ref().and_then(|range| {
            self.units
                .iter()
                .position(|unit| range.start >= unit.range.start && range.start <= unit.range.end)
        });
        match self.drag_block.take() {
            // In the edited unit, where in its text.
            Some(index) if Some(index) == edited => {
                if let Some(gpui_kit::component::input::InputHit {
                    area: gpui_kit::component::input::InputHitArea::Text { offset, .. },
                    ..
                }) = self.input.read(cx).hit_test(point)
                {
                    self.input
                        .update(cx, |input, cx| input.set_selected_range(offset..offset, cx));
                }
            }
            Some(index) => self.edit_unit(index, true, window, cx),
            None => {}
        }
    }

    /// Edits the unit edited last again, from the keyboard.
    pub fn resume(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(unit) = self
            .units
            .get(self.last_block.min(self.units.len().saturating_sub(1)))
            .cloned()
        {
            if unit.kind == LiveUnitKind::Table {
                self.edit_table_cell_in_range_at(unit.range, 0, 0, false, window, cx);
            } else {
                self.edit_range(unit.range, true, window, cx);
            }
        }
    }

    /// Reveals and selects a character range (e.g. when clicking a comment
    /// thread's "Show in document" button in Rendered or Preview mode).
    pub fn reveal_chars(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let bytes = super::comments::byte_range(&self.text, &range);
        let editable = !self.read_only && self.editor.read(cx).editable();
        if editable
            && let Some(unit) = self
                .units
                .iter()
                .find(|u| bytes.start >= u.range.start && bytes.end <= u.range.end)
                .cloned()
            && unit.kind != LiveUnitKind::Table
        {
            let local_start = bytes.start.saturating_sub(unit.range.start);
            let local_end = bytes.end.saturating_sub(unit.range.start);
            self.edit_range_at(unit.range, local_start, window, cx);
            self.input.update(cx, |input, cx| {
                input.set_selected_range(local_start..local_end, cx);
            });
            self.scroll_to_caret.set(true);
            cx.notify();
            return;
        }
        self.active = None;
        self.active_table = None;
        self.doc_selection = if bytes.start < bytes.end {
            Some((bytes.start, bytes.end))
        } else {
            None
        };
        if let Some(unit_idx) = self
            .units
            .iter()
            .position(|u| bytes.start >= u.range.start && bytes.start <= u.range.end)
        {
            let total = self.units.len().max(1) as f32;
            self.set_scroll_fraction(unit_idx as f32 / total, cx);
        }
        cx.notify();
    }

    fn edit_range(
        &mut self,
        range: Range<usize>,
        at_end: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A document this device may not change is only read here.
        if self.read_only || !self.editor.read(cx).editable() {
            return;
        }
        let source = self.text[range.clone()].to_owned();
        self.preferred_col = None;
        self.doc_selection = None;
        self.active_table = None;
        self.table_menu = None;
        self.active = Some(range);
        self.scroll_to_caret.set(true);
        let caret = if at_end { source.len() } else { 0 };
        self.input.update(cx, |input, cx| {
            input.set_value(source.clone(), window, cx);
            let (line, column) = line_and_column(&source, caret);
            input.set_cursor_position(Position::new(line, column), window, cx);
            input.focus(window, cx);
        });
        self.decorate(cx);
        cx.notify();
    }

    /// Shows every block rendered.
    pub fn stop_editing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.doc_selection = None;
        if self.text.trim().is_empty() {
            cx.notify();
            return;
        }
        self.active = None;
        self.active_table = None;
        self.table_menu = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Starts inline editing of one cell `(row, col)` in the table unit at
    /// `unit_index` (`row == 0` is the header row).
    pub fn edit_table_cell(
        &mut self,
        unit_index: usize,
        row: usize,
        col: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only || !self.editor.read(cx).editable() {
            return;
        }
        let Some(unit) = self.units.get(unit_index) else {
            return;
        };
        let table_range = unit.range.clone();
        self.last_block = unit_index;
        self.edit_table_cell_in_range(table_range, row, col, window, cx);
    }

    fn edit_table_cell_in_range(
        &mut self,
        table_range: Range<usize>,
        row: usize,
        col: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.edit_table_cell_in_range_at(table_range, row, col, true, window, cx);
    }

    fn edit_table_cell_in_range_at(
        &mut self,
        table_range: Range<usize>,
        row: usize,
        col: usize,
        at_end: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only || !self.editor.read(cx).editable() || table_range.end > self.text.len() {
            return;
        }
        let Some(table) = parse_gfm_table(&self.text[table_range.clone()]) else {
            return;
        };
        let row = row.min(table.row_count().saturating_sub(1));
        let col = col.min(table.col_count().saturating_sub(1));
        let cell_text = table.cell(row, col).to_owned();
        let caret = if at_end { cell_text.len() } else { 0 };
        self.active = None;
        self.doc_selection = None;
        self.preferred_col = None;
        self.table_menu = None;
        self.active_table = Some(ActiveTableCell {
            table_range,
            row,
            col,
        });
        self.scroll_to_caret.set(true);
        self.input.update(cx, |input, cx| {
            input.set_value(cell_text.clone(), window, cx);
            let (l, c) = line_and_column(&cell_text, caret);
            input.set_cursor_position(Position::new(l, c), window, cx);
            input.focus(window, cx);
        });
        self.decorate(cx);
        cx.notify();
    }

    fn apply_table_edit(
        &mut self,
        table_range: Range<usize>,
        table: ParsedTable,
        focus_cell: Option<(usize, usize)>,
        reload_input: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if table_range.end > self.text.len() {
            return;
        }
        let new_md = table.to_markdown();
        let mut next = String::with_capacity(self.text.len() + new_md.len());
        next.push_str(&self.text[..table_range.start]);
        next.push_str(&new_md);
        next.push_str(&self.text[table_range.end..]);
        let new_range = table_range.start..table_range.start + new_md.len();
        self.set_text_local(next.clone());
        self.editor
            .update(cx, |editor, cx| editor.replace_text(next, window, cx));
        if let Some((row, col)) = focus_cell {
            let row = row.min(table.row_count().saturating_sub(1));
            let col = col.min(table.col_count().saturating_sub(1));
            self.active = None;
            self.active_table = Some(ActiveTableCell {
                table_range: new_range,
                row,
                col,
            });
            self.scroll_to_caret.set(true);
            if reload_input {
                let cell_text = table.cell(row, col).to_owned();
                self.input.update(cx, |input, cx| {
                    input.set_value(cell_text.clone(), window, cx);
                    let (l, c) = line_and_column(&cell_text, cell_text.len());
                    input.set_cursor_position(Position::new(l, c), window, cx);
                    input.focus(window, cx);
                });
            }
        }
        self.decorate(cx);
        cx.notify();
    }

    /// Handles `Tab` / `Shift+Tab` inside an inline table cell: moves to the
    /// next/previous cell, auto-appending a new row when tabbing past the last
    /// cell.
    pub fn table_tab(
        &mut self,
        backward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(cell) = self.active_table.clone() else {
            return false;
        };
        if self.input.read(cx).is_composing() || cell.table_range.end > self.text.len() {
            return false;
        }
        let Some(mut table) = parse_gfm_table(&self.text[cell.table_range.clone()]) else {
            return false;
        };
        let rows = table.row_count();
        let cols = table.col_count();
        if backward {
            if cell.col > 0 {
                self.edit_table_cell_in_range(cell.table_range, cell.row, cell.col - 1, window, cx);
            } else if cell.row > 0 {
                self.edit_table_cell_in_range(cell.table_range, cell.row - 1, cols - 1, window, cx);
            }
        } else if cell.col + 1 < cols {
            self.edit_table_cell_in_range(cell.table_range, cell.row, cell.col + 1, window, cx);
        } else if cell.row + 1 < rows {
            self.edit_table_cell_in_range(cell.table_range, cell.row + 1, 0, window, cx);
        } else {
            let new_row = table.add_row(None);
            self.apply_table_edit(
                cell.table_range,
                table,
                Some((new_row, 0)),
                true,
                window,
                cx,
            );
        }
        true
    }

    /// Handles `Enter` / `Shift+Enter` inside an inline table cell: `Enter`
    /// moves down to the same column (appending a row at the bottom), while
    /// `Shift+Enter` inserts `<br>` inside the cell.
    pub fn table_enter(
        &mut self,
        shift: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(cell) = self.active_table.clone() else {
            return false;
        };
        if self.input.read(cx).is_composing() || cell.table_range.end > self.text.len() {
            return false;
        }
        if shift {
            self.input.update(cx, |input, cx| {
                input.insert("<br>", window, cx);
            });
            self.input_changed(window, cx);
            return true;
        }
        let Some(mut table) = parse_gfm_table(&self.text[cell.table_range.clone()]) else {
            return false;
        };
        if cell.row + 1 < table.row_count() {
            self.edit_table_cell_in_range(cell.table_range, cell.row + 1, cell.col, window, cx);
        } else {
            let new_row = table.add_row(None);
            self.apply_table_edit(
                cell.table_range,
                table,
                Some((new_row, cell.col)),
                true,
                window,
                cx,
            );
        }
        true
    }

    pub fn table_add_row(
        &mut self,
        unit_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only || !self.editor.read(cx).editable() {
            return;
        }
        let Some(range) = self.units.get(unit_index).map(|u| u.range.clone()) else {
            return;
        };
        let Some(mut table) = parse_gfm_table(&self.text[range.clone()]) else {
            return;
        };
        let new_row = table.add_row(None);
        self.apply_table_edit(range, table, Some((new_row, 0)), true, window, cx);
    }

    pub fn table_add_col(
        &mut self,
        unit_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only || !self.editor.read(cx).editable() {
            return;
        }
        let Some(range) = self.units.get(unit_index).map(|u| u.range.clone()) else {
            return;
        };
        let Some(mut table) = parse_gfm_table(&self.text[range.clone()]) else {
            return;
        };
        let new_col = table.add_col();
        self.apply_table_edit(range, table, Some((0, new_col)), true, window, cx);
    }

    pub fn table_delete_row(
        &mut self,
        unit_index: usize,
        row: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only || !self.editor.read(cx).editable() {
            return;
        }
        let Some(range) = self.units.get(unit_index).map(|u| u.range.clone()) else {
            return;
        };
        let Some(mut table) = parse_gfm_table(&self.text[range.clone()]) else {
            return;
        };
        if !table.delete_row(row) {
            return;
        }
        self.table_menu = None;
        let next_row = row.min(table.row_count().saturating_sub(1));
        let col = self.active_table.as_ref().map_or(0, |c| c.col);
        self.apply_table_edit(range, table, Some((next_row, col)), true, window, cx);
    }

    pub fn table_delete_col(
        &mut self,
        unit_index: usize,
        col: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only || !self.editor.read(cx).editable() {
            return;
        }
        let Some(range) = self.units.get(unit_index).map(|u| u.range.clone()) else {
            return;
        };
        let Some(mut table) = parse_gfm_table(&self.text[range.clone()]) else {
            return;
        };
        if !table.delete_col(col) {
            return;
        }
        self.table_menu = None;
        let row = self.active_table.as_ref().map_or(0, |c| c.row);
        let next_col = col.min(table.col_count().saturating_sub(1));
        self.apply_table_edit(range, table, Some((row, next_col)), true, window, cx);
    }

    pub fn table_set_align(
        &mut self,
        unit_index: usize,
        col: usize,
        align: TableAlign,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only || !self.editor.read(cx).editable() {
            return;
        }
        let Some(range) = self.units.get(unit_index).map(|u| u.range.clone()) else {
            return;
        };
        let Some(mut table) = parse_gfm_table(&self.text[range.clone()]) else {
            return;
        };
        table.set_align(col, align);
        self.table_menu = None;
        let focus = self.active_table.as_ref().map(|c| (c.row, c.col));
        self.apply_table_edit(range, table, focus, false, window, cx);
    }

    pub fn table_insert_row_at(
        &mut self,
        unit_index: usize,
        body_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only || !self.editor.read(cx).editable() {
            return;
        }
        let Some(range) = self.units.get(unit_index).map(|u| u.range.clone()) else {
            return;
        };
        let Some(mut table) = parse_gfm_table(&self.text[range.clone()]) else {
            return;
        };
        self.table_menu = None;
        let new_row = table.insert_row(body_index);
        self.apply_table_edit(range, table, Some((new_row, 0)), true, window, cx);
    }

    pub fn table_insert_col_at(
        &mut self,
        unit_index: usize,
        at_col: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only || !self.editor.read(cx).editable() {
            return;
        }
        let Some(range) = self.units.get(unit_index).map(|u| u.range.clone()) else {
            return;
        };
        let Some(mut table) = parse_gfm_table(&self.text[range.clone()]) else {
            return;
        };
        self.table_menu = None;
        let new_col = table.insert_col(at_col);
        self.apply_table_edit(range, table, Some((0, new_col)), true, window, cx);
    }

    pub fn table_move_row(
        &mut self,
        unit_index: usize,
        from_row: usize,
        to_row: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only || !self.editor.read(cx).editable() {
            return;
        }
        let Some(range) = self.units.get(unit_index).map(|u| u.range.clone()) else {
            return;
        };
        let Some(mut table) = parse_gfm_table(&self.text[range.clone()]) else {
            return;
        };
        self.table_menu = None;
        if !table.move_row(from_row, to_row) {
            return;
        }
        let col = self.active_table.as_ref().map_or(0, |c| c.col);
        self.apply_table_edit(range, table, Some((to_row, col)), true, window, cx);
    }

    pub fn table_move_col(
        &mut self,
        unit_index: usize,
        from_col: usize,
        to_col: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only || !self.editor.read(cx).editable() {
            return;
        }
        let Some(range) = self.units.get(unit_index).map(|u| u.range.clone()) else {
            return;
        };
        let Some(mut table) = parse_gfm_table(&self.text[range.clone()]) else {
            return;
        };
        self.table_menu = None;
        if !table.move_col(from_col, to_col) {
            return;
        }
        let row = self.active_table.as_ref().map_or(0, |c| c.row);
        self.apply_table_edit(range, table, Some((row, to_col)), true, window, cx);
    }

    fn toggle_table_menu(&mut self, menu: TableGrabMenu, cx: &mut Context<Self>) {
        if self.table_menu.as_ref() == Some(&menu) {
            self.table_menu = None;
        } else {
            self.table_menu = Some(menu);
        }
        cx.notify();
    }

    /// Moves to the block above or below when the caret leaves the edited
    /// block's first or last line, preserving the horizontal column; returns
    /// whether it moved.
    pub fn navigate(&mut self, up: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if let Some(cell) = self.active_table.clone() {
            if self.input.read(cx).is_composing() || cell.table_range.end > self.text.len() {
                return false;
            }
            let Some(table) = parse_gfm_table(&self.text[cell.table_range.clone()]) else {
                return false;
            };
            if up && cell.row > 0 {
                self.edit_table_cell_in_range(cell.table_range, cell.row - 1, cell.col, window, cx);
                return true;
            }
            if !up && cell.row + 1 < table.row_count() {
                self.edit_table_cell_in_range(cell.table_range, cell.row + 1, cell.col, window, cx);
                return true;
            }
            // Leaving the top or bottom edge of the table into surrounding units.
            let next = if up {
                self.units
                    .iter()
                    .rposition(|unit| unit.range.end < cell.table_range.start)
            } else {
                self.units
                    .iter()
                    .position(|unit| unit.range.start > cell.table_range.end)
            };
            if let Some(index) = next {
                self.active_table = None;
                let range = self.units[index].range.clone();
                self.last_block = index;
                self.edit_range_at(range, 0, window, cx);
                return true;
            }
            if !up && self.editor.read(cx).editable() {
                self.active_table = None;
                let mut next_text = self.text.clone();
                if !next_text.ends_with('\n') {
                    next_text.push('\n');
                }
                let end = next_text.len();
                self.set_text_local(next_text.clone());
                self.editor
                    .update(cx, |editor, cx| editor.replace_text(next_text, window, cx));
                self.last_block = self.units.len().saturating_sub(1);
                self.edit_range_at(end..end, 0, window, cx);
                return true;
            }
            return false;
        }
        let Some(active) = self.active.clone() else {
            return false;
        };
        let (value, cursor, has_selection, composing) = {
            let input = self.input.read(cx);
            (
                input.value().to_string(),
                input.cursor(),
                !input.selected_range().is_empty(),
                input.is_composing(),
            )
        };
        if composing || has_selection {
            return false;
        }
        let cursor = cursor.min(value.len());
        let at_edge = if up {
            !value[..cursor].contains('\n')
        } else {
            !value[cursor..].contains('\n')
        };
        if !at_edge {
            return false;
        }
        let col_chars = self.preferred_col.unwrap_or_else(|| {
            if up {
                value[..cursor].chars().count()
            } else {
                let line_start = value[..cursor].rfind('\n').map_or(0, |i| i + 1);
                value[line_start..cursor].chars().count()
            }
        });
        let next = if up {
            self.units
                .iter()
                .rposition(|unit| unit.range.end < active.start)
        } else {
            self.units
                .iter()
                .position(|unit| unit.range.start > active.end)
        };
        let Some(index) = next else {
            // At the bottom of a closed multi-line block (Code / Table /
            // FrontMatter) at the end of the document, pressing Down creates a
            // new blank line below so the user can always exit the block.
            if !up
                && self.editor.read(cx).editable()
                && self.units.iter().any(|u| {
                    unit_overlaps_active(u, &active)
                        && (u.kind.is_multiline_block()
                            || matches!(u.kind, LiveUnitKind::CodeFenceClose { .. }))
                })
            {
                let mut next_text = self.text.clone();
                if !next_text.ends_with('\n') {
                    next_text.push('\n');
                }
                let end = next_text.len();
                self.set_text_local(next_text.clone());
                self.editor
                    .update(cx, |editor, cx| editor.replace_text(next_text, window, cx));
                self.last_block = self.units.len().saturating_sub(1);
                self.edit_range_at(end..end, 0, window, cx);
                return true;
            }
            return false;
        };
        if self.units[index].kind == LiveUnitKind::Table {
            let table_range = self.units[index].range.clone();
            let row = if up {
                parse_gfm_table(&self.text[table_range.clone()])
                    .map_or(0, |t| t.row_count().saturating_sub(1))
            } else {
                0
            };
            self.last_block = index;
            self.edit_table_cell_in_range(table_range, row, 0, window, cx);
            return true;
        }
        let range = self.units[index].range.clone();
        let target = &self.text[range.clone()];
        let caret = if up {
            let last_line_start = target.rfind('\n').map_or(0, |i| i + 1);
            let line_text = &target[last_line_start..];
            last_line_start + char_col_to_byte(line_text, col_chars)
        } else {
            let first_line_end = target.find('\n').unwrap_or(target.len());
            let line_text = &target[..first_line_end];
            char_col_to_byte(line_text, col_chars)
        };
        self.last_block = index;
        self.edit_range_at(range, caret, window, cx);
        self.preferred_col = Some(col_chars);
        true
    }

    /// Moves to the previous unit when pressing Left at offset 0, or the next
    /// unit when pressing Right at the end of the active unit.
    pub fn navigate_horizontal(
        &mut self,
        left: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let (len, cursor, has_selection, composing) = {
            let input = self.input.read(cx);
            (
                input.value().len(),
                input.cursor(),
                !input.selected_range().is_empty(),
                input.is_composing(),
            )
        };
        if composing || has_selection {
            return false;
        }
        if let Some(cell) = self.active_table.clone() {
            if cell.table_range.end > self.text.len() {
                return false;
            }
            let Some(table) = parse_gfm_table(&self.text[cell.table_range.clone()]) else {
                return false;
            };
            let rows = table.row_count();
            let cols = table.col_count();
            if left && cursor == 0 {
                if cell.col > 0 {
                    self.edit_table_cell_in_range_at(
                        cell.table_range,
                        cell.row,
                        cell.col - 1,
                        true,
                        window,
                        cx,
                    );
                    return true;
                }
                if cell.row > 0 {
                    self.edit_table_cell_in_range_at(
                        cell.table_range,
                        cell.row - 1,
                        cols - 1,
                        true,
                        window,
                        cx,
                    );
                    return true;
                }
                if let Some(prev) = self
                    .units
                    .iter()
                    .rposition(|unit| unit.range.end < cell.table_range.start)
                {
                    self.active_table = None;
                    let range = self.units[prev].range.clone();
                    self.last_block = prev;
                    self.edit_range(range, true, window, cx);
                    return true;
                }
            } else if !left && cursor == len {
                if cell.col + 1 < cols {
                    self.edit_table_cell_in_range_at(
                        cell.table_range,
                        cell.row,
                        cell.col + 1,
                        false,
                        window,
                        cx,
                    );
                    return true;
                }
                if cell.row + 1 < rows {
                    self.edit_table_cell_in_range_at(
                        cell.table_range,
                        cell.row + 1,
                        0,
                        false,
                        window,
                        cx,
                    );
                    return true;
                }
                if let Some(next) = self
                    .units
                    .iter()
                    .position(|unit| unit.range.start > cell.table_range.end)
                {
                    self.active_table = None;
                    let range = self.units[next].range.clone();
                    self.last_block = next;
                    self.edit_range(range, false, window, cx);
                    return true;
                }
            }
            return false;
        }
        let Some(active) = self.active.clone() else {
            return false;
        };
        if left && cursor == 0 {
            if let Some(prev) = self
                .units
                .iter()
                .rposition(|unit| unit.range.end < active.start)
            {
                let range = self.units[prev].range.clone();
                self.last_block = prev;
                if self.units[prev].kind == LiveUnitKind::Table
                    && let Some(table) = parse_gfm_table(&self.text[range.clone()])
                {
                    self.edit_table_cell_in_range_at(
                        range,
                        table.row_count().saturating_sub(1),
                        table.col_count().saturating_sub(1),
                        true,
                        window,
                        cx,
                    );
                } else {
                    self.edit_range(range, true, window, cx);
                }
                return true;
            }
        } else if !left
            && cursor == len
            && let Some(next) = self
                .units
                .iter()
                .position(|unit| unit.range.start > active.end)
        {
            let range = self.units[next].range.clone();
            self.last_block = next;
            if self.units[next].kind == LiveUnitKind::Table {
                self.edit_table_cell_in_range_at(range, 0, 0, false, window, cx);
            } else {
                self.edit_range(range, false, window, cx);
            }
            return true;
        }
        false
    }

    /// Merges the active line/unit with the previous unit when Backspace is
    /// pressed at offset 0 (removing the single newline separator between them).
    pub fn merge_backward(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.editor.read(cx).editable() {
            return false;
        }
        let Some(active) = self.active.clone() else {
            return false;
        };
        let (value, cursor, has_selection, composing) = {
            let input = self.input.read(cx);
            (
                input.value().to_string(),
                input.cursor(),
                !input.selected_range().is_empty(),
                input.is_composing(),
            )
        };
        if composing || has_selection || cursor != 0 {
            return false;
        }
        let Some(prev_idx) = self
            .units
            .iter()
            .rposition(|unit| unit.range.end < active.start)
        else {
            return false;
        };
        let prev = self.units[prev_idx].clone();
        if matches!(prev.kind, LiveUnitKind::FrontMatter | LiveUnitKind::Table) {
            return false;
        }
        let join_caret = prev.range.len();
        self.record_undo(active.start);
        let mut next = String::with_capacity(self.text.len());
        next.push_str(&self.text[..prev.range.end]);
        next.push_str(&value);
        next.push_str(&self.text[active.end..]);
        let new_end = prev.range.end + value.len();
        self.set_text_local(next.clone());
        self.editor
            .update(cx, |editor, cx| editor.replace_text(next, window, cx));
        self.last_block = prev_idx;
        self.edit_range_at(prev.range.start..new_end, join_caret, window, cx);
        true
    }

    /// Merges the active line/unit with the next unit when Delete is pressed
    /// at the end of the active unit.
    pub fn merge_forward(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.editor.read(cx).editable() {
            return false;
        }
        let Some(active) = self.active.clone() else {
            return false;
        };
        let (value, cursor, has_selection, composing) = {
            let input = self.input.read(cx);
            (
                input.value().to_string(),
                input.cursor(),
                !input.selected_range().is_empty(),
                input.is_composing(),
            )
        };
        if composing || has_selection || cursor != value.len() {
            return false;
        }
        let Some(next_idx) = self
            .units
            .iter()
            .position(|unit| unit.range.start > active.end)
        else {
            return false;
        };
        let next_unit = self.units[next_idx].clone();
        if matches!(
            next_unit.kind,
            LiveUnitKind::FrontMatter | LiveUnitKind::Table
        ) {
            return false;
        }
        let join_caret = value.len();
        self.record_undo(active.end);
        let mut next = String::with_capacity(self.text.len());
        next.push_str(&self.text[..active.start]);
        next.push_str(&value);
        next.push_str(&self.text[next_unit.range.start..]);
        let new_end = active.start + value.len() + next_unit.range.len();
        self.set_text_local(next.clone());
        self.editor
            .update(cx, |editor, cx| editor.replace_text(next, window, cx));
        self.edit_range_at(active.start..new_end, join_caret, window, cx);
        true
    }

    fn edit_range_at(
        &mut self,
        range: Range<usize>,
        caret: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.editor.read(cx).editable() {
            return;
        }
        let source = self.text[range.clone()].to_owned();
        let caret = boundary(&source, caret);
        self.preferred_col = None;
        self.doc_selection = None;
        self.active_table = None;
        self.table_menu = None;
        let doc_cursor = range.start + caret;
        self.active = Some(range);
        self.scroll_to_caret.set(true);
        self.input.update(cx, |input, cx| {
            input.set_value(source.clone(), window, cx);
            let (line, column) = line_and_column(&source, caret);
            input.set_cursor_position(Position::new(line, column), window, cx);
            input.focus(window, cx);
        });
        if self.editor.read(cx).nvim_is_insert() {
            self.editor.update(cx, |editor, cx| {
                editor.sync_body_cursor_offset(doc_cursor, window, cx);
            });
        }
        self.decorate(cx);
        cx.notify();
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
        self.record_undo(range.start + self.input.read(cx).cursor().min(range.len()));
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
        if super::preview::embeds_attachment(&self.text) {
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
                // Neovim Visual selection and block cursor inside the active block.
                if self.editor.read(cx).nvim_ready() {
                    let (mode, line, col, selection) = {
                        let st = self.editor.read(cx).nvim_state();
                        (st.mode, st.line, st.col, st.selection)
                    };
                    let primary = cx.theme().primary;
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
                            let style = if matches!(mode, super::nvim::NvimMode::Replace) {
                                gpui_kit::HighlightStyle {
                                    background_color: Some(primary.opacity(0.28)),
                                    underline: Some(gpui_kit::UnderlineStyle {
                                        thickness: px(2.),
                                        color: Some(primary),
                                        wavy: false,
                                    }),
                                    ..Default::default()
                                }
                            } else {
                                gpui_kit::HighlightStyle {
                                    color: Some(cx.theme().primary_foreground),
                                    background_color: Some(primary),
                                    ..Default::default()
                                }
                            };
                            decorations.push(gpui_kit::component::input::TextDecoration::new(
                                (s - active.start)..(e - active.start),
                                style,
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

    /// The Markdown view's text of a rendered block, made anew when its
    /// source changes or fonts are added, with the comments on it marked.
    fn block_text(
        &mut self,
        index: usize,
        source: &str,
        range: &Range<usize>,
        cx: &mut Context<Self>,
    ) -> Entity<TextViewState> {
        let generation = super::late_fonts::generation(cx);
        let fresh = self
            .block_texts
            .get(&index)
            .is_some_and(|block| block.generation == generation);
        if !fresh {
            let state = cx.new(|cx| TextViewState::markdown(source, cx).selectable(true));
            self.block_texts.insert(
                index,
                BlockText {
                    generation,
                    source: source.to_owned(),
                    state,
                    marked: None,
                },
            );
        }
        let start = presence::char_offset(&self.text, range.start);
        let length = source.chars().count();
        let marks: Vec<(Range<usize>, bool)> = self
            .marks
            .iter()
            .filter_map(|mark| {
                let from = mark.range.start.saturating_sub(start).min(length);
                let to = mark.range.end.saturating_sub(start).min(length);
                (mark.range.end > start && from < to).then_some((from..to, mark.active))
            })
            .collect();
        let warning = cx.theme().warning;
        let block = self.block_texts.get_mut(&index).expect("made above");
        if block.source != source {
            block.source = source.to_owned();
            block
                .state
                .update(cx, |state, cx| state.set_text(source, cx));
        }
        let state = block.state.clone();
        let rendered = state.read(cx).rendered_text();
        let landed = rendered.source() == source;
        if landed && block.marked.as_ref() != Some(&marks) {
            block.marked = Some(marks.clone());
            let highlights: Vec<RangeHighlight> = marks
                .iter()
                .filter_map(|(range, active)| {
                    let bytes = super::comments::byte_range(source, range);
                    Some(RangeHighlight::new(
                        rendered.range_for_source(bytes)?,
                        warning.opacity(if *active { 0.4 } else { 0.18 }),
                    ))
                })
                .collect();
            state.update(cx, |state, cx| {
                if highlights.is_empty() {
                    state.clear_range_highlights(cx);
                } else {
                    let _ = state.set_range_highlights(highlights, cx);
                }
            });
        } else if !landed {
            // Marked once the text's parse lands, which draws the editor
            // again, as it read the text here.
            block.marked = None;
        }
        state
    }

    /// Renders one inline Markdown string using GPUI `StyledText` (or
    /// `InteractiveText` when links are present so clicking a link navigates
    /// directly without entering edit mode).
    fn render_inline_for_unit(
        &self,
        id: ElementId,
        source: &str,
        strike_all: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut rendered = render_inline_styled(source, cx);
        if strike_all && !rendered.text.is_empty() {
            rendered.highlights.insert(
                0,
                (
                    0..rendered.text.len(),
                    HighlightStyle {
                        color: Some(cx.theme().muted_foreground),
                        strikethrough: Some(StrikethroughStyle {
                            thickness: px(1.),
                            color: Some(cx.theme().muted_foreground),
                        }),
                        ..Default::default()
                    },
                ),
            );
        }
        let styled = StyledText::new(rendered.text).with_highlights(rendered.highlights);
        if rendered.links.is_empty() {
            styled.into_any_element()
        } else {
            let ranges: Vec<Range<usize>> = rendered.links.iter().map(|(r, _)| r.clone()).collect();
            let hover_links: Vec<(Range<usize>, SharedString)> = rendered
                .links
                .iter()
                .map(|(r, u)| (r.clone(), SharedString::from(u.clone())))
                .collect();
            let tooltip_links = hover_links.clone();
            let hovered_for_hover = self.hovered_link_url.clone();
            let hovered_for_move = self.hovered_link_url.clone();
            let down_links: Vec<(Range<usize>, String)> = rendered.links.clone();
            let up_links: Vec<(Range<usize>, String)> = rendered.links;
            let text_layout_down = styled.layout().clone();
            let text_layout_up = styled.layout().clone();
            let pending_down = self.pending_link_click.clone();
            let pending_up = self.pending_link_click.clone();
            let workspace = self.editor.read(cx).workspace();
            let docs_for_move = self.workspace_docs.clone();
            let docs_for_hover = self.workspace_docs.clone();
            let entity = cx.entity().downgrade();
            div()
                .on_mouse_down(
                    MouseButton::Left,
                    move |event: &MouseDownEvent, _window, cx| {
                        let hit = text_layout_down
                            .index_for_position(event.position)
                            .ok()
                            .and_then(|offset| {
                                down_links
                                    .iter()
                                    .find(|(range, _)| range.contains(&offset))
                                    .map(|(_, url)| url.clone())
                            });
                        if let Some(url) = hit {
                            *pending_down.borrow_mut() = Some(url);
                            cx.stop_propagation();
                        } else {
                            *pending_down.borrow_mut() = None;
                        }
                    },
                )
                .on_mouse_up(
                    MouseButton::Left,
                    move |event: &MouseUpEvent, window, cx| {
                        let Some(pressed_url) = pending_up.borrow_mut().take() else {
                            return;
                        };
                        let released_url = text_layout_up
                            .index_for_position(event.position)
                            .ok()
                            .and_then(|offset| {
                                up_links
                                    .iter()
                                    .find(|(range, _)| range.contains(&offset))
                                    .map(|(_, url)| url.clone())
                            });
                        if released_url.as_deref() == Some(pressed_url.as_str()) {
                            cx.stop_propagation();
                            if let Some(fn_id) = pressed_url.strip_prefix("#fn:") {
                                let fn_id = fn_id.to_owned();
                                let _ = entity.update(cx, |this, cx| {
                                    this.jump_to_footnote(&fn_id, window, cx);
                                });
                            } else if let Some(block_id) = pressed_url.strip_prefix("#^") {
                                let block_id = block_id.to_owned();
                                let _ = entity.update(cx, |this, cx| {
                                    this.jump_to_block_id(&block_id, window, cx);
                                });
                            } else if let Some(heading) = pressed_url.strip_prefix('#') {
                                let heading = heading.to_owned();
                                let _ = entity.update(cx, |this, cx| {
                                    this.jump_to_heading(&heading, window, cx);
                                });
                            } else if super::links::classify(&pressed_url)
                                == super::links::LinkTarget::Refused
                                && !pressed_url.contains(':')
                            {
                                let target = pressed_url.clone();
                                let _ = entity.update(cx, |this, cx| {
                                    this.open_wikilink(&target, window, cx);
                                });
                            } else {
                                super::links::activate(&pressed_url, window, cx);
                            }
                        }
                    },
                )
                .on_mouse_move(move |event: &MouseMoveEvent, window, cx| {
                    let entry = hovered_for_move.borrow().clone();
                    if let Some((url, anchor)) = entry {
                        let dx = f32::from(event.position.x - anchor.x).abs();
                        let dy = f32::from(event.position.y - anchor.y).abs();
                        if dx <= 24. && dy <= 24. {
                            if let Some(resolved) =
                                resolve_hover_document_url(&url, workspace, &docs_for_move.borrow())
                            {
                                super::links::notify_document_hover(
                                    &resolved,
                                    event.position,
                                    window,
                                    cx,
                                );
                            }
                        } else {
                            *hovered_for_move.borrow_mut() = None;
                        }
                    }
                })
                .child(
                    InteractiveText::new(id, styled)
                        .on_hover(move |offset, event, window, cx| {
                            let found = offset.and_then(|offset| {
                                hover_links
                                    .iter()
                                    .find(|(range, _)| range.contains(&offset))
                                    .map(|(_, url)| url.clone())
                            });
                            *hovered_for_hover.borrow_mut() =
                                found.clone().map(|url| (url, event.position));
                            if let Some(url) = found
                                && let Some(resolved) = resolve_hover_document_url(
                                    &url,
                                    workspace,
                                    &docs_for_hover.borrow(),
                                )
                            {
                                super::links::notify_document_hover(
                                    &resolved,
                                    event.position,
                                    window,
                                    cx,
                                );
                            }
                        })
                        .tooltip(move |offset, window, cx| {
                            tooltip_links
                                .iter()
                                .find(|(range, _)| range.contains(&offset))
                                .and_then(|(_, url)| match super::links::classify(url) {
                                    super::links::LinkTarget::External(_) => {
                                        Some(super::links::hover_tooltip(url, window, cx))
                                    }
                                    _ => None,
                                })
                        })
                        // Keep clickable ranges registered so GPUI sets the
                        // pointer cursor over links; actual click activation
                        // runs on the wrapper div's mouse_down/mouse_up above.
                        .on_click(ranges, |_, _, _| {}),
                )
                .into_any_element()
        }
    }

    /// Paints normal vertical caret bars + compact name pills for remote
    /// collaborators positioned on a non-active rendered line.
    fn render_remote_carets_overlay(
        &self,
        raw_text: &str,
        display_text: String,
        line_start_char: usize,
        content_char_offset: usize,
        here: &[Caret],
        cx: &App,
    ) -> Option<AnyElement> {
        if here.is_empty() {
            return None;
        }
        let marks: Vec<(usize, Hsla, SharedString)> = here
            .iter()
            .map(|caret| {
                let rel_char = caret
                    .head
                    .saturating_sub(line_start_char + content_char_offset);
                let byte_at = map_source_char_to_display_byte(raw_text, &display_text, rel_char);
                (
                    byte_at,
                    presence::color(caret.color, cx),
                    SharedString::from(caret.name.clone()),
                )
            })
            .collect();
        let fg = cx.theme().primary_foreground;
        Some(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, cx| {
                    let style = window.text_style();
                    let font = style.font();
                    let font_size = style.font_size.to_pixels(window.rem_size());
                    let shaped = if display_text.is_empty() {
                        None
                    } else {
                        Some(window.text_system().shape_line(
                            SharedString::from(display_text.clone()),
                            font_size,
                            &[TextRun {
                                len: display_text.len(),
                                font: font.clone(),
                                color: style.color,
                                background_color: None,
                                underline: None,
                                strikethrough: None,
                            }],
                            None,
                        ))
                    };
                    let mut badge_font = font;
                    badge_font.weight = FontWeight::MEDIUM;
                    let badge_font_size = px(10.5);
                    let badge_h = px(15.);
                    let pad_x = px(4.);
                    for (idx, (byte_at, color, name)) in marks.iter().enumerate() {
                        let x = shaped
                            .as_ref()
                            .map_or(px(0.), |line| line.x_for_index(*byte_at));
                        let caret_x = bounds.origin.x + x;
                        let bar = Bounds::new(
                            point(caret_x, bounds.origin.y),
                            size(px(2.), bounds.size.height.max(px(14.))),
                        );
                        window.paint_quad(fill(bar, *color));

                        if !name.is_empty() {
                            let label = window.text_system().shape_line(
                                name.clone(),
                                badge_font_size,
                                &[TextRun {
                                    len: name.len(),
                                    font: badge_font.clone(),
                                    color: fg,
                                    background_color: None,
                                    underline: None,
                                    strikethrough: None,
                                }],
                                None,
                            );
                            let pill_w = label.width + pad_x * 2.;
                            let pill_y = bounds.origin.y
                                - badge_h
                                - px(1.)
                                - (badge_h + px(2.)) * (idx as f32);
                            let pill = Bounds::new(point(caret_x, pill_y), size(pill_w, badge_h));
                            window.paint_quad(fill(pill, *color).corner_radii(px(3.)));
                            let _ = label.paint(
                                point(caret_x + pad_x, pill_y + px(1.)),
                                badge_h,
                                TextAlign::Left,
                                None,
                                window,
                                cx,
                            );
                        }
                    }
                },
            )
            .absolute()
            .inset_0()
            .into_any_element(),
        )
    }

    fn render_unit(
        &mut self,
        index: usize,
        unit: &LiveUnit,
        char_range: (usize, usize),
        code_highlights: &CodeBlockHighlights,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let workspace = self.editor.read(cx).workspace();
        let editable = !self.read_only && self.editor.read(cx).editable();
        let source = self.text[unit.range.clone()].to_owned();
        let (start, end) = char_range;
        let here: Vec<Caret> = self
            .carets
            .iter()
            .filter(|caret| (start..=end).contains(&caret.head))
            .cloned()
            .collect();
        let nvim_selected = {
            let ed = self.editor.read(cx);
            if ed.nvim_ready()
                && let Some(sel) = ed.nvim_state().selection
            {
                if unit.range.is_empty() {
                    let min_line = sel.anchor_line.min(sel.head_line);
                    let max_line = sel.anchor_line.max(sel.head_line);
                    let unit_line = self.text[..unit.range.start.min(self.text.len())]
                        .bytes()
                        .filter(|&b| b == b'\n')
                        .count();
                    unit_line >= min_line && unit_line <= max_line
                } else {
                    super::nvim::visual_byte_ranges(&self.text, ed.nvim_state().mode, sel)
                        .into_iter()
                        .any(|r| r.start < unit.range.end && r.end > unit.range.start)
                }
            } else {
                false
            }
        };
        let doc_selected = self.doc_selection_range().is_some_and(|sel| {
            if unit.range.is_empty() {
                sel.start <= unit.range.start && sel.end > unit.range.start
            } else {
                sel.start < unit.range.end && sel.end > unit.range.start
            }
        });
        let row_selected = nvim_selected || doc_selected;
        let visual_bg = cx.theme().primary.opacity(0.2);
        let drag_block_index = index;

        let content: AnyElement = match &unit.kind {
            LiveUnitKind::Blank => {
                let (_, lh, _) = unit_typography(ActiveBlockStyle::Body);
                div()
                    .relative()
                    .h(lh)
                    .w_full()
                    .children(self.render_remote_carets_overlay(
                        "",
                        String::new(),
                        start,
                        0,
                        &here,
                        cx,
                    ))
                    .into_any_element()
            }
            LiveUnitKind::Rule => {
                let (_, lh, _) = unit_typography(ActiveBlockStyle::Body);
                div()
                    .relative()
                    .h(lh)
                    .w_full()
                    .flex()
                    .items_center()
                    .child(div().h(px(1.)).w_full().bg(cx.theme().border))
                    .children(self.render_remote_carets_overlay(
                        "",
                        String::new(),
                        start,
                        0,
                        &here,
                        cx,
                    ))
                    .into_any_element()
            }
            LiveUnitKind::Heading(level) => {
                let (fs, lh, fw) = unit_typography(ActiveBlockStyle::Heading(*level));
                let trimmed = source.trim_start();
                let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
                let body = trimmed[hashes..].trim_start();
                let prefix_chars = source[..source.len() - body.len()].chars().count();
                let display_text = render_inline_styled(body, cx).text;
                div()
                    .relative()
                    .w_full()
                    .min_h(lh)
                    .text_size(fs)
                    .line_height(lh)
                    .font_weight(fw)
                    .child(self.render_inline_for_unit(
                        ElementId::NamedInteger("rendered-inline".into(), index as u64),
                        body,
                        false,
                        cx,
                    ))
                    .children(self.render_remote_carets_overlay(
                        body,
                        display_text,
                        start,
                        prefix_chars,
                        &here,
                        cx,
                    ))
                    .into_any_element()
            }
            LiveUnitKind::Paragraph => {
                if B::renders_block(&source) {
                    let view = match self.views.get(&source) {
                        Some(view) => Some(view.clone()),
                        None => {
                            let created = B::markdown_view(
                                &self.backend,
                                source.clone().into(),
                                workspace,
                                window,
                                cx,
                            );
                            if let Some(view) = &created {
                                let document = self.editor.read(cx).resource();
                                B::set_markdown_document(view, document, cx);
                                B::set_markdown_attachments(view, self.attachments.clone(), cx);
                                if let Ok(preview) =
                                    view.clone().downcast::<super::preview::Preview>()
                                {
                                    preview.update(cx, |preview, cx| preview.set_inline(true, cx));
                                }
                                self.views.insert(source.clone(), view.clone());
                            }
                            created
                        }
                    };
                    if let Some(view) = view {
                        let interactive = is_interactive_attachment_embed(&source);
                        return div()
                            .id(ElementId::NamedInteger(
                                "rendered-block".into(),
                                index as u64,
                            ))
                            .test_support()
                            .w_full()
                            .py_1()
                            .pl_2()
                            .border_l_2()
                            .border_color(transparent_black())
                            .when(!interactive, |this| {
                                this.on_click(cx.listener(
                                    move |this, event: &ClickEvent, window, cx| {
                                        this.edit_unit_at_point(
                                            index,
                                            event.position(),
                                            window,
                                            cx,
                                        );
                                    },
                                ))
                            })
                            .on_drag_move(cx.listener(
                                move |this,
                                      event: &DragMoveEvent<super::dragging::DraggedItem>,
                                      _,
                                      _| {
                                    if event.bounds.contains(&event.event.position) {
                                        this.drag_block = Some(index);
                                    }
                                },
                            ))
                            .child(view.into_any_element())
                            .into_any_element();
                    }
                }
                let (fs, lh, fw) = unit_typography(ActiveBlockStyle::Body);
                let display_text = render_inline_styled(&source, cx).text;
                div()
                    .relative()
                    .w_full()
                    .min_h(lh)
                    .text_size(fs)
                    .line_height(lh)
                    .font_weight(fw)
                    .child(self.render_inline_for_unit(
                        ElementId::NamedInteger("rendered-inline".into(), index as u64),
                        &source,
                        false,
                        cx,
                    ))
                    .children(self.render_remote_carets_overlay(
                        &source,
                        display_text,
                        start,
                        0,
                        &here,
                        cx,
                    ))
                    .into_any_element()
            }
            LiveUnitKind::Quote {
                depth,
                content_start,
            } => {
                let (fs, lh, fw) = unit_typography(ActiveBlockStyle::Quote);
                let body = source.get(*content_start..).unwrap_or("");
                let prefix_chars = source[..(*content_start).min(source.len())].chars().count();
                let display_text = render_inline_styled(body, cx).text;
                let mut inner = div()
                    .relative()
                    .w_full()
                    .min_h(lh)
                    .text_size(fs)
                    .line_height(lh)
                    .font_weight(fw)
                    .text_color(cx.theme().muted_foreground)
                    .child(self.render_inline_for_unit(
                        ElementId::NamedInteger("rendered-inline".into(), index as u64),
                        body,
                        false,
                        cx,
                    ))
                    .children(self.render_remote_carets_overlay(
                        body,
                        display_text,
                        start,
                        prefix_chars,
                        &here,
                        cx,
                    ));
                for _ in 0..(*depth).max(1) {
                    inner = div()
                        .w_full()
                        .pl_3()
                        .border_l_2()
                        .border_color(cx.theme().muted_foreground.opacity(0.5))
                        .child(inner);
                }
                inner.into_any_element()
            }
            LiveUnitKind::ListItem {
                indent,
                ordered,
                task,
                content_start,
            } => {
                let (fs, lh, fw) = unit_typography(ActiveBlockStyle::Body);
                let body = source.get(*content_start..).unwrap_or("");
                let prefix_chars = source[..(*content_start).min(source.len())].chars().count();
                let display_text = render_inline_styled(body, cx).text;
                let indent_rem = rems((*indent as f32) * 0.6);
                let muted = cx.theme().muted_foreground;
                let primary = cx.theme().primary;
                let checked = task.as_ref().is_some_and(|(c, _)| *c);
                let prefix: AnyElement = if let Some((is_checked, marker_rel)) = task {
                    let doc_range =
                        (unit.range.start + marker_rel.start)..(unit.range.start + marker_rel.end);
                    let next_checked = !*is_checked;
                    let checkbox_bg = if *is_checked {
                        primary
                    } else {
                        transparent_black()
                    };
                    let checkbox_border = if *is_checked { primary } else { muted };
                    let check_fg = cx.theme().primary_foreground;
                    div()
                        .id(ElementId::NamedInteger(
                            "rendered-task".into(),
                            index as u64,
                        ))
                        .h(lh)
                        .mr_2()
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .when(editable, |this| {
                            this.on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.toggle_task_range(doc_range.clone(), next_checked, window, cx);
                            }))
                        })
                        .child(
                            div()
                                .size(rems(0.9375))
                                .rounded(px(3.5))
                                .border(px(1.5))
                                .border_color(checkbox_border)
                                .bg(checkbox_bg)
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_xs()
                                .text_color(check_fg)
                                .when(*is_checked, |this| {
                                    this.child(
                                        gpui_kit::component::Icon::new(
                                            gpui_kit::assets::IconName::Check,
                                        )
                                        .size(px(11.)),
                                    )
                                }),
                        )
                        .into_any_element()
                } else if let Some(num) = ordered {
                    div()
                        .min_w(rems(1.4))
                        .pr_1()
                        .h(lh)
                        .text_size(fs)
                        .line_height(lh)
                        .text_color(muted)
                        .child(num.clone())
                        .into_any_element()
                } else {
                    div()
                        .min_w(rems(1.1))
                        .h(lh)
                        .text_size(fs)
                        .line_height(lh)
                        .text_color(muted)
                        .child("•")
                        .into_any_element()
                };
                h_flex()
                    .w_full()
                    .min_h(lh)
                    .pl(indent_rem)
                    .items_start()
                    .child(prefix)
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .text_size(fs)
                            .line_height(lh)
                            .font_weight(fw)
                            .child(self.render_inline_for_unit(
                                ElementId::NamedInteger("rendered-inline".into(), index as u64),
                                body,
                                checked,
                                cx,
                            ))
                            .children(self.render_remote_carets_overlay(
                                body,
                                display_text,
                                start,
                                prefix_chars,
                                &here,
                                cx,
                            )),
                    )
                    .into_any_element()
            }
            LiveUnitKind::CodeFenceOpen {
                block_start,
                language,
                has_body,
                has_close,
            } => {
                let code_bg = cx.theme().muted.opacity(0.45);
                let code_border = cx.theme().border;
                let block_active = self.active_code_block_start() == Some(*block_start);
                let card = if block_active {
                    let (fs, lh, fw) = unit_typography(ActiveBlockStyle::Code);
                    let mono = cx.theme().mono_font_family.clone();
                    div()
                        .id(ElementId::NamedInteger(
                            "rendered-code-fence-open".into(),
                            index as u64,
                        ))
                        .test_support()
                        .relative()
                        .flex_1()
                        .min_w_0()
                        .px_3()
                        .pt(px(4.))
                        .min_h(lh)
                        .text_size(fs)
                        .line_height(lh)
                        .font_weight(fw)
                        .font_family(mono)
                        .text_color(cx.theme().muted_foreground.opacity(0.65))
                        .rounded_t(cx.theme().radius)
                        .when(!has_body && !has_close, |this| {
                            this.pb(px(4.)).rounded_b(cx.theme().radius).border_b_1()
                        })
                        .bg(code_bg)
                        .border_t_1()
                        .border_l_1()
                        .border_r_1()
                        .border_color(code_border)
                        .child(StyledText::new(source))
                        .into_any_element()
                } else {
                    let cap_h = if *has_body || language.is_empty() {
                        px(10.)
                    } else {
                        px(22.)
                    };
                    div()
                        .relative()
                        .flex_1()
                        .min_w_0()
                        .px_3()
                        .h(cap_h)
                        .rounded_t(cx.theme().radius)
                        .when(!has_body && !has_close, |this| {
                            this.rounded_b(cx.theme().radius).border_b_1()
                        })
                        .bg(code_bg)
                        .border_t_1()
                        .border_l_1()
                        .border_r_1()
                        .border_color(code_border)
                        .when(!language.is_empty(), |this| {
                            this.child(
                                div()
                                    .absolute()
                                    .top(px(4.))
                                    .right_3()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(language.clone()),
                            )
                        })
                        .into_any_element()
                };
                return h_flex()
                    .id(ElementId::NamedInteger(
                        "rendered-block".into(),
                        index as u64,
                    ))
                    .test_support()
                    .w_full()
                    .items_start()
                    .mt(px(4.))
                    .pl_2()
                    .border_l_2()
                    .border_color(transparent_black())
                    .when(row_selected, |this| this.bg(visual_bg))
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        this.edit_unit_at_point(index, event.position(), window, cx);
                    }))
                    .on_drag_move(cx.listener(
                        move |this, event: &DragMoveEvent<super::dragging::DraggedItem>, _, _| {
                            if event.bounds.contains(&event.event.position) {
                                this.drag_block = Some(drag_block_index);
                            }
                        },
                    ))
                    .child(card)
                    .into_any_element();
            }
            LiveUnitKind::CodeLine {
                block_start,
                is_last_unclosed,
            } => {
                let (fs, lh, fw) = unit_typography(ActiveBlockStyle::Code);
                let mono = cx.theme().mono_font_family.clone();
                let code_bg = cx.theme().muted.opacity(0.45);
                let code_border = cx.theme().border;
                let line_highlights = code_highlights
                    .get(block_start)
                    .map(|(body_start, spans)| {
                        slice_code_highlights(spans, *body_start, &unit.range)
                    })
                    .unwrap_or_default();
                return h_flex()
                    .id(ElementId::NamedInteger(
                        "rendered-block".into(),
                        index as u64,
                    ))
                    .test_support()
                    .w_full()
                    .items_start()
                    .pl_2()
                    .border_l_2()
                    .border_color(transparent_black())
                    .when(row_selected, |this| this.bg(visual_bg))
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        this.edit_unit_at_point(index, event.position(), window, cx);
                    }))
                    .on_drag_move(cx.listener(
                        move |this, event: &DragMoveEvent<super::dragging::DraggedItem>, _, _| {
                            if event.bounds.contains(&event.event.position) {
                                this.drag_block = Some(drag_block_index);
                            }
                        },
                    ))
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .px_3()
                            .min_h(lh)
                            .text_size(fs)
                            .line_height(lh)
                            .font_weight(fw)
                            .font_family(mono)
                            .text_color(cx.theme().foreground)
                            .bg(code_bg)
                            .border_l_1()
                            .border_r_1()
                            .border_color(code_border)
                            .when(*is_last_unclosed, |this| {
                                this.pb(px(10.))
                                    .mb(px(4.))
                                    .rounded_b(cx.theme().radius)
                                    .border_b_1()
                            })
                            .when(!source.is_empty(), |this| {
                                this.child(
                                    div()
                                        .id(ElementId::NamedInteger(
                                            "rendered-code-line".into(),
                                            index as u64,
                                        ))
                                        .test_support()
                                        .w_full()
                                        .child(
                                            StyledText::new(source.clone())
                                                .with_highlights(line_highlights),
                                        ),
                                )
                            })
                            .children(self.render_remote_carets_overlay(
                                &source,
                                source.clone(),
                                start,
                                0,
                                &here,
                                cx,
                            )),
                    )
                    .into_any_element();
            }
            LiveUnitKind::CodeFenceClose { block_start } => {
                let code_bg = cx.theme().muted.opacity(0.45);
                let code_border = cx.theme().border;
                let block_active = self.active_code_block_start() == Some(*block_start);
                let card = if block_active {
                    let (fs, lh, fw) = unit_typography(ActiveBlockStyle::Code);
                    let mono = cx.theme().mono_font_family.clone();
                    div()
                        .id(ElementId::NamedInteger(
                            "rendered-code-fence-close".into(),
                            index as u64,
                        ))
                        .test_support()
                        .flex_1()
                        .min_w_0()
                        .px_3()
                        .pb(px(4.))
                        .min_h(lh)
                        .text_size(fs)
                        .line_height(lh)
                        .font_weight(fw)
                        .font_family(mono)
                        .text_color(cx.theme().muted_foreground.opacity(0.65))
                        .rounded_b(cx.theme().radius)
                        .bg(code_bg)
                        .border_b_1()
                        .border_l_1()
                        .border_r_1()
                        .border_color(code_border)
                        .child(StyledText::new(source))
                        .into_any_element()
                } else {
                    div()
                        .flex_1()
                        .min_w_0()
                        .px_3()
                        .h(px(10.))
                        .rounded_b(cx.theme().radius)
                        .bg(code_bg)
                        .border_b_1()
                        .border_l_1()
                        .border_r_1()
                        .border_color(code_border)
                        .into_any_element()
                };
                return h_flex()
                    .id(ElementId::NamedInteger(
                        "rendered-block".into(),
                        index as u64,
                    ))
                    .test_support()
                    .w_full()
                    .items_start()
                    .mb(px(4.))
                    .pl_2()
                    .border_l_2()
                    .border_color(transparent_black())
                    .when(row_selected, |this| this.bg(visual_bg))
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        this.edit_unit_at_point(index, event.position(), window, cx);
                    }))
                    .on_drag_move(cx.listener(
                        move |this, event: &DragMoveEvent<super::dragging::DraggedItem>, _, _| {
                            if event.bounds.contains(&event.event.position) {
                                this.drag_block = Some(drag_block_index);
                            }
                        },
                    ))
                    .child(card)
                    .into_any_element();
            }
            LiveUnitKind::Embed(embed) => {
                let cache_key = format!(
                    "{}#{}#^{}",
                    embed.target,
                    embed.heading.as_deref().unwrap_or(""),
                    embed.block_id.as_deref().unwrap_or("")
                );
                self.ensure_embed_loaded(cache_key.clone(), embed, workspace, cx);
                let entry = self
                    .embed_cache
                    .get(&cache_key)
                    .cloned()
                    .unwrap_or(EmbedCacheEntry::Loading);
                let (fs, lh, _) = unit_typography(ActiveBlockStyle::Body);
                let (border, muted, radius, fg, bg) = {
                    let t = cx.theme();
                    (
                        t.border,
                        t.muted_foreground,
                        t.radius,
                        t.foreground,
                        t.muted.opacity(0.28),
                    )
                };
                let label = match (&embed.alias, &embed.heading, &embed.block_id) {
                    (Some(alias), _, _) => alias.clone(),
                    (None, Some(h), _) => format!("{} › {}", embed.target, h),
                    (None, None, Some(b)) => format!("{} ^{}", embed.target, b),
                    (None, None, None) => embed.target.clone(),
                };
                let mut card = v_flex()
                    .id(ElementId::NamedInteger(
                        "rendered-embed".into(),
                        index as u64,
                    ))
                    .test_support()
                    .w_full()
                    .px_3()
                    .py_2()
                    .gap_1()
                    .rounded(radius)
                    .bg(bg)
                    .border_l_2()
                    .border_color(border)
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(muted)
                            .child(label),
                    );
                match entry {
                    EmbedCacheEntry::Loading => {
                        card = card.child(div().text_xs().text_color(muted).child("…"));
                    }
                    EmbedCacheEntry::Missing => {
                        card = card.child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(embed.target.clone()),
                        );
                    }
                    EmbedCacheEntry::Ready { lines } => {
                        for (line_idx, line) in lines.into_iter().enumerate() {
                            card = card.child(
                                div()
                                    .w_full()
                                    .min_h(lh)
                                    .text_size(fs * 0.95)
                                    .line_height(lh)
                                    .text_color(fg)
                                    .when(!line.is_empty(), |this| {
                                        this.child(self.render_inline_for_unit(
                                            ElementId::NamedInteger(
                                                "rendered-embed-line".into(),
                                                ((index as u64) << 16) | (line_idx as u64),
                                            ),
                                            &line,
                                            false,
                                            cx,
                                        ))
                                    }),
                            );
                        }
                    }
                }
                div().w_full().py_1().child(card).into_any_element()
            }
            LiveUnitKind::Image(image) => {
                let allowed = super::links::content_image(&image.url);
                let muted = cx.theme().muted_foreground;
                let radius = cx.theme().radius;
                if let Some(safe_url) = allowed {
                    let mut img_el = img(safe_url)
                        .rounded(radius)
                        .max_w_full()
                        .object_fit(ObjectFit::Contain);
                    if let Some(w) = image.width {
                        img_el = img_el.w(px(w as f32));
                    }
                    if let Some(h) = image.height {
                        img_el = img_el.h(px(h as f32));
                    }
                    v_flex()
                        .id(ElementId::NamedInteger(
                            "rendered-image".into(),
                            index as u64,
                        ))
                        .test_support()
                        .w_full()
                        .py_1()
                        .gap_1()
                        .child(img_el)
                        .when(!image.alt.is_empty(), |this| {
                            this.child(div().text_xs().text_color(muted).child(image.alt.clone()))
                        })
                        .into_any_element()
                } else {
                    div()
                        .id(ElementId::NamedInteger(
                            "rendered-image".into(),
                            index as u64,
                        ))
                        .test_support()
                        .w_full()
                        .py_1()
                        .text_xs()
                        .text_color(muted)
                        .child(if image.alt.is_empty() {
                            image.url.clone()
                        } else {
                            image.alt.clone()
                        })
                        .into_any_element()
                }
            }
            LiveUnitKind::FootnoteDef { id, content_start } => {
                let (fs, lh, _) = unit_typography(ActiveBlockStyle::Body);
                let body = source.get(*content_start..).unwrap_or("");
                let muted = cx.theme().muted_foreground;
                h_flex()
                    .w_full()
                    .min_h(lh)
                    .gap_2()
                    .items_start()
                    .text_size(fs * 0.9)
                    .line_height(lh)
                    .text_color(muted)
                    .child(
                        div()
                            .id(ElementId::NamedInteger(
                                "rendered-footnote-def".into(),
                                index as u64,
                            ))
                            .test_support()
                            .flex_shrink_0()
                            .px(px(4.))
                            .rounded(px(4.))
                            .bg(cx.theme().muted.opacity(0.6))
                            .text_xs()
                            .text_color(cx.theme().link)
                            .child(format!("[{id}]")),
                    )
                    .child(div().flex_1().min_w_0().child(self.render_inline_for_unit(
                        ElementId::NamedInteger("rendered-inline".into(), index as u64),
                        body,
                        false,
                        cx,
                    )))
                    .into_any_element()
            }
            LiveUnitKind::Callout {
                kind,
                title,
                foldable,
            } => {
                let (accent, icon, radius, fg) = {
                    use gpui_kit::assets::IconName as Lucide;
                    let theme = cx.theme();
                    let (accent, icon) = match kind.as_str() {
                        "tip" | "hint" | "important" => (theme.success, Lucide::Lightbulb),
                        "warning" | "caution" | "attention" => {
                            (theme.warning, Lucide::TriangleAlert)
                        }
                        "danger" | "error" | "bug" | "failure" | "fail" | "missing" => {
                            (theme.danger, Lucide::CircleX)
                        }
                        "example" => (theme.accent_foreground, Lucide::List),
                        "quote" | "cite" => (theme.muted_foreground, Lucide::Quote),
                        "success" | "check" | "done" => (theme.success, Lucide::Check),
                        "question" | "help" | "faq" => (theme.warning, Lucide::CircleQuestionMark),
                        _ => (theme.primary, Lucide::Info),
                    };
                    (accent, icon, theme.radius, theme.foreground)
                };
                let default_collapsed = *foldable == Some(false);
                let collapsed = self
                    .callout_collapsed
                    .get(&unit.range.start)
                    .copied()
                    .unwrap_or(default_collapsed);
                let start_offset = unit.range.start;
                let (fs, lh, _) = unit_typography(ActiveBlockStyle::Body);
                let header = h_flex()
                    .w_full()
                    .gap_2()
                    .items_center()
                    .text_size(fs)
                    .line_height(lh)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(accent)
                    .child(gpui_kit::component::Icon::new(icon).size(px(15.)))
                    .child(div().flex_1().min_w_0().child(title.clone()))
                    .when(foldable.is_some(), |this| {
                        this.child(
                            div()
                                .id(ElementId::NamedInteger("callout-fold".into(), index as u64))
                                .test_support()
                                .px_1()
                                .rounded(px(4.))
                                .cursor_pointer()
                                .text_xs()
                                .hover(|s| s.bg(accent.opacity(0.15)))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_callout_fold(start_offset, default_collapsed, cx);
                                }))
                                .child(
                                    gpui_kit::component::Icon::new(if collapsed {
                                        gpui_kit::assets::IconName::ChevronRight
                                    } else {
                                        gpui_kit::assets::IconName::ChevronDown
                                    })
                                    .size(px(13.)),
                                ),
                        )
                    });
                let body_lines = callout_body_lines(&source);
                let mut card = v_flex()
                    .id(ElementId::NamedInteger(
                        "rendered-callout".into(),
                        index as u64,
                    ))
                    .test_support()
                    .w_full()
                    .px_3()
                    .py_2()
                    .gap_1()
                    .rounded(radius)
                    .bg(accent.opacity(0.08))
                    .border_l_4()
                    .border_color(accent)
                    .child(header);
                if !collapsed {
                    for (line_idx, body_line) in body_lines.into_iter().enumerate() {
                        card = card.child(
                            div()
                                .w_full()
                                .min_h(lh)
                                .text_size(fs)
                                .line_height(lh)
                                .text_color(fg)
                                .when(!body_line.is_empty(), |this| {
                                    this.child(self.render_inline_for_unit(
                                        ElementId::NamedInteger(
                                            "rendered-callout-line".into(),
                                            ((index as u64) << 16) | (line_idx as u64),
                                        ),
                                        body_line,
                                        false,
                                        cx,
                                    ))
                                }),
                        );
                    }
                }
                div().w_full().py_1().child(card).into_any_element()
            }
            LiveUnitKind::MathBlock => {
                let expr = math_block_body(&source);
                let fenced = format!("```math\n{expr}\n```");
                let view = match self.views.get(&fenced) {
                    Some(view) => Some(view.clone()),
                    None if !B::renders_block(&fenced) => None,
                    None => {
                        let created = B::markdown_view(
                            &self.backend,
                            fenced.clone().into(),
                            workspace,
                            window,
                            cx,
                        );
                        if let Some(view) = &created {
                            if let Ok(preview) = view.clone().downcast::<super::preview::Preview>()
                            {
                                preview.update(cx, |preview, cx| preview.set_inline(true, cx));
                            }
                            self.views.insert(fenced, view.clone());
                        }
                        created
                    }
                };
                if let Some(view) = view {
                    div()
                        .id(ElementId::NamedInteger(
                            "rendered-math-block".into(),
                            index as u64,
                        ))
                        .test_support()
                        .w_full()
                        .py_1()
                        .child(view.into_any_element())
                        .into_any_element()
                } else {
                    let (fs, lh, _) = unit_typography(ActiveBlockStyle::Code);
                    div()
                        .id(ElementId::NamedInteger(
                            "rendered-math-block".into(),
                            index as u64,
                        ))
                        .test_support()
                        .w_full()
                        .py_1()
                        .child(
                            div()
                                .w_full()
                                .px_3()
                                .py_2()
                                .rounded(cx.theme().radius)
                                .bg(cx.theme().muted.opacity(0.35))
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_size(fs)
                                .line_height(lh)
                                .text_center()
                                .italic()
                                .text_color(cx.theme().foreground)
                                .child(expr.to_owned()),
                        )
                        .into_any_element()
                }
            }
            LiveUnitKind::Table => {
                if let Some(table) = parse_gfm_table(&source) {
                    return self.render_table_unit(
                        index,
                        unit,
                        &table,
                        row_selected,
                        visual_bg,
                        cx,
                    );
                }
                let block = Block {
                    range: unit.range.clone(),
                    kind: BlockKind::Table,
                };
                let part = block_part(&block, &source, false);
                let content_parts = content_chain("rendered");
                let tv = super::links::guard(TextView::new(&self.block_text(
                    index,
                    &source,
                    &unit.range,
                    cx,
                )));
                div()
                    .w_full()
                    .py_1()
                    .themed(&within(&content_parts, part), cx)
                    .child(theme_parts::text_view(tv, &content_parts, cx))
                    .into_any_element()
            }
            LiveUnitKind::FrontMatter | LiveUnitKind::Code { .. } => {
                let block = Block {
                    range: unit.range.clone(),
                    kind: match &unit.kind {
                        LiveUnitKind::FrontMatter => BlockKind::FrontMatter,
                        LiveUnitKind::Code { language } => BlockKind::Code {
                            language: language.clone(),
                        },
                        LiveUnitKind::Table => BlockKind::Table,
                        _ => BlockKind::Paragraph,
                    },
                };
                let view = match self.views.get(&source) {
                    Some(view) => Some(view.clone()),
                    None if !B::renders_block(&source) => None,
                    None => {
                        let created = B::markdown_view(
                            &self.backend,
                            source.clone().into(),
                            workspace,
                            window,
                            cx,
                        );
                        if let Some(view) = &created {
                            let document = self.editor.read(cx).resource();
                            B::set_markdown_document(view, document, cx);
                            B::set_markdown_attachments(view, self.attachments.clone(), cx);
                            if let Ok(preview) = view.clone().downcast::<super::preview::Preview>()
                            {
                                preview.update(cx, |preview, cx| preview.set_inline(true, cx));
                            }
                            self.views.insert(source.clone(), view.clone());
                        }
                        created
                    }
                };
                let part = block_part(&block, &source, view.is_some());
                let content_parts = content_chain("rendered");
                let properties = (unit.kind == LiveUnitKind::FrontMatter)
                    .then(|| super::properties::render(&source, true, cx))
                    .flatten();
                let inner = match (properties, view) {
                    (Some(properties), _) => properties,
                    (None, Some(view)) => view.into_any_element(),
                    (None, None) => {
                        let tv = super::links::guard(TextView::new(&self.block_text(
                            index,
                            &source,
                            &unit.range,
                            cx,
                        )));
                        theme_parts::text_view(tv, &content_parts, cx).into_any_element()
                    }
                };
                div()
                    .w_full()
                    .py_1()
                    .themed(&within(&content_parts, part), cx)
                    .child(inner)
                    .into_any_element()
            }
        };

        let foldable = fold_end_index(&self.units, index).is_some();
        let is_folded = foldable && self.folded_starts.contains(&unit.range.start);
        let fold_start = unit.range.start;
        let muted = cx.theme().muted_foreground;

        h_flex()
            .id(ElementId::NamedInteger(
                "rendered-block".into(),
                index as u64,
            ))
            .group("rendered-unit")
            .test_support()
            .relative()
            .w_full()
            .items_start()
            .gap_2()
            .pl_2()
            .py(px(1.))
            .border_l_2()
            .border_color(transparent_black())
            .when(row_selected, |this| this.bg(visual_bg))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.edit_unit_at_point(index, event.position(), window, cx);
            }))
            .on_drag_move(cx.listener(
                move |this, event: &DragMoveEvent<super::dragging::DraggedItem>, _, _| {
                    if event.bounds.contains(&event.event.position) {
                        this.drag_block = Some(drag_block_index);
                    }
                },
            ))
            .when(foldable, |this| {
                this.child(
                    div()
                        .id(ElementId::NamedInteger(
                            "rendered-fold-toggle".into(),
                            index as u64,
                        ))
                        .test_support()
                        .absolute()
                        .left(px(-16.))
                        .top(px(2.))
                        .w(px(16.))
                        .h(px(20.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .text_xs()
                        .text_color(if is_folded {
                            muted
                        } else {
                            transparent_black()
                        })
                        .when(!is_folded, |s| {
                            s.group_hover("rendered-unit", |s| s.text_color(muted))
                        })
                        .hover(|s| s.text_color(cx.theme().foreground))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.toggle_fold(fold_start, cx);
                        }))
                        .child(
                            gpui_kit::component::Icon::new(if is_folded {
                                gpui_kit::assets::IconName::ChevronRight
                            } else {
                                gpui_kit::assets::IconName::ChevronDown
                            })
                            .size(px(13.)),
                        ),
                )
            })
            .child(div().flex_1().min_w_0().child(content))
            .into_any_element()
    }
}

/// Whether `source` embeds a non-image attachment (such as a PDF viewer or
/// file card) whose inner controls should receive clicks without switching the
/// block into Markdown source mode.
fn is_interactive_attachment_embed(source: &str) -> bool {
    if !super::preview::embeds_attachment(source) {
        return false;
    }
    let mut rest = source;
    while let Some(pos) = rest.find("](") {
        let after = &rest[pos + 2..];
        if let Some(end) = after.find(')') {
            let url = &after[..end];
            if let Some(key) = super::preview::attachment_key(url) {
                let name = key.strip_prefix("attachments/").unwrap_or(key);
                if super::attachments::AttachmentKind::of(name, None)
                    != super::attachments::AttachmentKind::Image
                {
                    return true;
                }
            }
            rest = &after[end + 1..];
        } else {
            break;
        }
    }
    false
}

/// Returns the 1-based line number of byte `offset` in `text`.
fn line_number_at(text: &str, offset: usize) -> usize {
    let clamped = offset.min(text.len());
    text[..clamped].bytes().filter(|&b| b == b'\n').count() + 1
}

/// Hybrid relative line number label: shows the absolute 1-based line number on
/// `active_line` and the relative distance on all other lines.
fn relative_line_number_label(line: usize, active_line: usize) -> String {
    if line == active_line {
        line.to_string()
    } else {
        line.abs_diff(active_line).to_string()
    }
}

/// Wraps a rendered row with a subtle hybrid relative line number gutter when
/// Neovim relative line numbers are enabled.
fn wrap_relative_gutter(
    row: AnyElement,
    line: usize,
    active_line: usize,
    enabled: bool,
    cx: &App,
) -> AnyElement {
    if !enabled {
        return row;
    }
    let is_active = line == active_line;
    let color = if is_active {
        cx.theme().foreground
    } else {
        cx.theme().muted_foreground.opacity(0.65)
    };
    let weight = if is_active {
        FontWeight::MEDIUM
    } else {
        FontWeight::NORMAL
    };
    h_flex()
        .w_full()
        .items_start()
        .gap_1()
        .child(
            div()
                .w(px(32.))
                .flex_shrink_0()
                .pt(px(3.))
                .pr_1()
                .text_right()
                .font_family(cx.theme().mono_font_family.clone())
                .text_xs()
                .font_weight(weight)
                .text_color(color)
                .child(relative_line_number_label(line, active_line)),
        )
        .child(div().flex_1().min_w_0().child(row))
        .into_any_element()
}

/// Applies the edit that turns `base` into `local` to `remote`, which
/// differs from `base` by others' edits.
fn rebase(base: &str, local: &str, remote: &str) -> String {
    let Some((start, removed, inserted)) = super::text::splice(base, local) else {
        return remote.to_owned();
    };
    let from = boundary(remote, map_offset(base, remote, start));
    let to = boundary(remote, map_offset(base, remote, start + removed)).max(from);
    format!("{}{inserted}{}", &remote[..from], &remote[to..])
}

/// The nearest character boundary at or before `offset`.
fn boundary(text: &str, offset: usize) -> usize {
    let mut offset = offset.min(text.len());
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

/// Converts a character column within a single line to its UTF-8 byte offset,
/// clamping to the end of `line`.
fn char_col_to_byte(line: &str, col_chars: usize) -> usize {
    line.char_indices()
        .nth(col_chars)
        .map_or(line.len(), |(byte, _)| byte)
}

/// Whether `unit` overlaps the active editing byte range (handling zero-length
/// blank lines accurately).
fn unit_overlaps_active(unit: &LiveUnit, active: &Range<usize>) -> bool {
    if unit.range.is_empty() && active.is_empty() {
        unit.range.start == active.start
    } else if unit.range.is_empty() {
        unit.range.start >= active.start && unit.range.start <= active.end
    } else if active.is_empty() {
        active.start >= unit.range.start && active.start <= unit.range.end
    } else {
        unit.range.start < active.end && unit.range.end > active.start
    }
}

/// Computes `(start_char, end_char)` for every Live Preview unit in a single
/// O(N) pass over `text`.
fn unit_char_ranges(text: &str, units: &[LiveUnit]) -> Vec<(usize, usize)> {
    let mut out = Vec::with_capacity(units.len());
    let mut byte_pos = 0usize;
    let mut char_pos = 0usize;
    for unit in units {
        let s = unit.range.start.min(text.len());
        let e = unit.range.end.min(text.len());
        if s >= byte_pos {
            char_pos += text[byte_pos..s].chars().count();
            byte_pos = s;
        } else {
            char_pos = text[..s].chars().count();
            byte_pos = s;
        }
        let start_char = char_pos;
        if e >= byte_pos {
            char_pos += text[byte_pos..e].chars().count();
            byte_pos = e;
        }
        out.push((start_char, char_pos));
    }
    out
}

impl<B: Hooks> Focusable for RenderedEditor<B> {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl<B: Hooks> EventEmitter<Scrolled> for RenderedEditor<B> {}

impl<B: Hooks> Render for RenderedEditor<B> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.editor.read(cx).is_pending() {
            return div().relative().size_full().child(
                div()
                    .id("rendered-editor")
                    .test_support()
                    .key_context("RenderedEditor")
                    .track_focus(&self.focus)
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .themed(&editor_chain("rendered"), cx)
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(Spinner::new().color(cx.theme().muted_foreground))
                            .child(tr("editor.loading")),
                    ),
            );
        }
        let doc_editable = self.editor.read(cx).editable();
        let editable = !self.read_only && doc_editable;
        let units = self.units.clone();
        let char_ranges = unit_char_ranges(&self.text, &units);
        let code_highlights = self.compute_code_block_highlights(cx);
        let mut children: Vec<AnyElement> = Vec::new();
        let mut input_shown = false;
        let active = self.active.clone();
        let (show_rel, active_line) = {
            let ed = self.editor.read(cx);
            (
                ed.nvim_ready() && ed.relative_line_numbers(),
                ed.nvim_state().line.max(1),
            )
        };
        let active_start_line = active
            .as_ref()
            .map(|r| line_number_at(&self.text, r.start))
            .unwrap_or(active_line);
        let mut hidden_until: Option<usize> = None;
        for (index, unit) in units.iter().enumerate() {
            let overlaps = active
                .as_ref()
                .is_some_and(|active| unit_overlaps_active(unit, active));
            if overlaps {
                if !input_shown {
                    let row = self.render_input(window, cx);
                    children.push(wrap_relative_gutter(
                        row,
                        active_start_line,
                        active_line,
                        show_rel,
                        cx,
                    ));
                    input_shown = true;
                }
                continue;
            }
            if let Some(until) = hidden_until
                && index <= until
            {
                continue;
            }
            if let Some(active) = &active
                && !input_shown
                && unit.range.start >= active.end
            {
                let row = self.render_input(window, cx);
                children.push(wrap_relative_gutter(
                    row,
                    active_start_line,
                    active_line,
                    show_rel,
                    cx,
                ));
                input_shown = true;
            }
            let unit_line = line_number_at(&self.text, unit.range.start);
            let row = self.render_unit(
                index,
                unit,
                char_ranges[index],
                &code_highlights,
                window,
                cx,
            );
            children.push(wrap_relative_gutter(
                row,
                unit_line,
                active_line,
                show_rel,
                cx,
            ));
            if self.folded_starts.contains(&unit.range.start)
                && let Some(end_idx) = fold_end_index(&units, index)
            {
                hidden_until = Some(hidden_until.map_or(end_idx, |cur| cur.max(end_idx)));
            }
        }
        if active.is_some() && !input_shown {
            let row = self.render_input(window, cx);
            children.push(wrap_relative_gutter(
                row,
                active_start_line,
                active_line,
                show_rel,
                cx,
            ));
        }
        // Views of blocks that are gone are dropped.
        let mut sources: std::collections::HashSet<String> = units
            .iter()
            .filter(|u| u.kind.is_multiline_block() || matches!(u.kind, LiveUnitKind::Paragraph))
            .map(|u| match u.kind {
                LiveUnitKind::MathBlock => {
                    format!(
                        "```math\n{}\n```",
                        math_block_body(&self.text[u.range.clone()])
                    )
                }
                _ => self.text[u.range.clone()].to_owned(),
            })
            .collect();
        self.views
            .retain(|source, _| sources.remove(source) || sources.contains(source));
        // The placeholders follow the interface's language: this view's,
        // and those of the document's title and text it shows.
        let language = crate::i18n::current();
        if self.language != Some(language) {
            self.language = Some(language);
            self.editor
                .update(cx, |editor, cx| editor.follow_language(window, cx));
        }
        let empty = self.units.is_empty() && active.is_none();
        let title = self.editor.read(cx).title_input().clone();
        let editor = self.editor.clone();
        let scroll_area = div()
            .id("rendered-editor")
            .test_support()
            .key_context("RenderedEditor")
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if !this.read_only && this.editor.read(cx).editable() {
                    this.handle_nvim_key(event, window, cx);
                }
            }))
            .capture_action(cx.listener(|this, _: &Undo, window, cx| {
                if !this.editor.read(cx).nvim_ready() && this.undo(window, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &Redo, window, cx| {
                if !this.editor.read(cx).nvim_ready() && this.redo(window, cx) {
                    cx.stop_propagation();
                }
            }))
            .relative()
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .on_scroll(cx.listener(|_, _, window, cx| {
                cx.defer_in(window, |_, _, cx| cx.emit(Scrolled));
            }))
            .flex()
            .flex_col()
            .items_center()
            .themed(&editor_chain("rendered"), cx)
            .child(
                v_flex()
                    .id(if self.read_only {
                        "preview-content"
                    } else {
                        "rendered-content"
                    })
                    .test_support()
                    .flex_shrink_0()
                    .w_full()
                    .max_w(rems(super::panes::READABLE))
                    .px_8()
                    .pt_8()
                    .pb_16()
                    .gap_0()
                    .themed(&content_chain("rendered"), cx)
                    .when(!doc_editable, |this| {
                        this.child(super::editor::read_only_notice(cx))
                    })
                    // The title above the text, as its first heading: Enter
                    // in it goes on to the text's first line.
                    .child(
                        div()
                            .pb_3()
                            .capture_action(cx.listener(move |this, action: &Enter, window, cx| {
                                if action.secondary || title.read(cx).is_composing() {
                                    return;
                                }
                                cx.stop_propagation();
                                editor.update(cx, |editor, cx| editor.save_now(cx));
                                if let Some(first) = this.units.first().cloned() {
                                    if first.kind == LiveUnitKind::Table {
                                        this.edit_table_cell_in_range_at(
                                            first.range,
                                            0,
                                            0,
                                            false,
                                            window,
                                            cx,
                                        );
                                    } else {
                                        this.edit_range(first.range, false, window, cx);
                                    }
                                } else {
                                    this.edit_range(0..0, false, window, cx);
                                }
                            }))
                            .child(super::editor::title_field(
                                self.editor.read(cx).title_input(),
                                editable,
                            )),
                    )
                    .children(children)
                    // Empty canvas below the last block: clicking it appends a
                    // new paragraph and starts editing immediately.
                    .when(editable, |this| {
                        this.child(
                            div()
                                .id("rendered-canvas-tail")
                                .h(rems(8.))
                                .w_full()
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.append_block(window, cx);
                                })),
                        )
                    }),
            )
            .when(empty && editable, |this| {
                this.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        let end = this.text.len();
                        this.edit_range(0..end, true, window, cx)
                    }),
                )
            });
        div()
            .relative()
            .size_full()
            .child(scroll_area)
            .vertical_scrollbar(&self.scroll)
            .children(self.editor.read(cx).render_nvim_cmdline(cx))
    }
}

impl<B: Hooks> RenderedEditor<B> {
    /// Resolves a `[[Title]]` or `[[Title#Heading]]` wikilink against the
    /// current workspace's documents and opens the matching document.
    fn open_wikilink(&mut self, target: &str, window: &mut Window, cx: &mut Context<Self>) {
        let (doc_title, _heading) = match target.split_once('#') {
            Some((title, heading)) => (title.trim(), Some(heading.trim())),
            None => (target.trim(), None),
        };
        if doc_title.is_empty() {
            return;
        }
        let workspace = self.editor.read(cx).workspace();
        let reply = self.backend.documents(workspace);
        let title_owned = doc_title.to_owned();
        let fallback_url = target.to_owned();
        super::backend::settle_in(self, window, cx, reply, move |_, result, window, cx| {
            if let Ok(docs) = result
                && let Some(doc) = docs.iter().find(|doc| {
                    !doc.is_folder()
                        && doc.trashed.is_none()
                        && doc.title.trim().eq_ignore_ascii_case(&title_owned)
                })
            {
                let link = super::links::document_link(workspace, doc.resource);
                super::links::activate(&link, window, cx);
            } else {
                super::links::activate(&fallback_url, window, cx);
            }
        });
    }

    fn render_empty_line_nvim_cursor(&self, cx: &App) -> Option<AnyElement> {
        let ed = self.editor.read(cx);
        if !ed.nvim_ready() || matches!(ed.nvim_state().mode, super::nvim::NvimMode::Insert) {
            return None;
        }
        let active = self.active.as_ref()?;
        let st = ed.nvim_state();
        if super::nvim::block_cursor_byte_range(&self.text, st.line, st.col).is_some() {
            return None;
        }
        let doc_offset = super::nvim::nvim_pos_to_byte_offset(&self.text, st.line, st.col);
        if doc_offset < active.start || doc_offset > active.end {
            return None;
        }
        let local_offset = doc_offset - active.start;
        let input = self.input.clone();
        let color = cx.theme().primary;
        let is_replace = matches!(st.mode, super::nvim::NvimMode::Replace);
        Some(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, cx| {
                    let Some(at) = input
                        .read(cx)
                        .range_to_bounds(&(local_offset..local_offset))
                    else {
                        return;
                    };
                    let cursor_bounds = if is_replace {
                        Bounds::new(
                            point(at.origin.x, at.bottom() - px(2.)),
                            size(px(8.), px(2.)),
                        )
                    } else {
                        Bounds::new(at.origin, size(px(8.), at.size.height.max(px(14.))))
                    };
                    window.with_content_mask(Some(ContentMask { bounds }), |window| {
                        window.paint_quad(fill(cursor_bounds, color).corner_radii(px(1.)));
                    });
                },
            )
            .absolute()
            .inset_0()
            .into_any_element(),
        )
    }

    fn render_input(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let value = self.input.read(cx).value();
        let active_kind = self.active_unit().map(|u| u.kind.clone());
        let style = match &active_kind {
            Some(
                LiveUnitKind::CodeFenceOpen { .. }
                | LiveUnitKind::CodeLine { .. }
                | LiveUnitKind::CodeFenceClose { .. },
            ) => ActiveBlockStyle::Code,
            _ => active_block_style(value.as_ref()),
        };
        let (fs, lh, fw) = unit_typography(style);
        let mono = cx.theme().mono_font_family.clone();
        let editable = !self.read_only && self.editor.read(cx).editable();
        if !editable {
            return div().into_any_element();
        }
        self.input.update(cx, |input, _| {
            input.set_editor_paddings(Edges::default());
        });
        let mut field = div()
            .relative()
            .w_full()
            .min_h(lh)
            .text_size(fs)
            .line_height(lh)
            .font_weight(fw)
            .text_color(cx.theme().foreground);
        if matches!(style, ActiveBlockStyle::Code | ActiveBlockStyle::Table) {
            field = field.font_family(mono);
        }
        let pending_click = self.pending_click.clone();
        let scroll_to_caret = self.scroll_to_caret.clone();
        let scroll_for_caret = self.scroll.clone();
        let input_for_click = self.input.clone();
        let editor_for_click = self.editor.clone();
        let focus_for_click = self.focus.clone();
        let click_resolver = canvas(
            |_, _, _| {},
            move |bounds, _, window, cx| {
                if scroll_to_caret.get() {
                    let viewport = scroll_for_caret.bounds();
                    if viewport.size.height <= px(1.) {
                        window.refresh();
                    } else {
                        scroll_to_caret.set(false);
                        let target = input_for_click
                            .read(cx)
                            .cursor_layout()
                            .map(|(b, _)| b)
                            .unwrap_or(bounds);
                        let margin = px(48.).min(viewport.size.height / 3.);
                        let offset = scroll_for_caret.offset();
                        let max_y = scroll_for_caret.max_offset().y;
                        let mut next_y = offset.y;
                        if target.bottom() + margin > viewport.bottom() {
                            next_y -= (target.bottom() + margin) - viewport.bottom();
                        } else if target.top() - margin < viewport.top() {
                            next_y += viewport.top() - (target.top() - margin);
                        }
                        let clamped_y = next_y.clamp(-max_y, px(0.));
                        if (f32::from(clamped_y) - f32::from(offset.y)).abs() > 0.5 {
                            scroll_for_caret.set_offset(point(offset.x, clamped_y));
                            window.refresh();
                        }
                    }
                }
                let Some((unit_start, pt)) = pending_click.get() else {
                    return;
                };
                let Some(text_bounds) = input_for_click.read(cx).text_bounds() else {
                    window.refresh();
                    return;
                };
                pending_click.set(None);
                let hit_pt = if !input_for_click.read(cx).value().contains('\n') {
                    point(pt.x, text_bounds.center().y)
                } else {
                    pt
                };
                let hit = input_for_click.read(cx).hit_test(hit_pt);
                let offset = match hit {
                    Some(gpui_kit::component::input::InputHit {
                        area: gpui_kit::component::input::InputHitArea::Text { offset, .. },
                        ..
                    }) => Some(offset),
                    _ => None,
                };
                let input = input_for_click.clone();
                let editor = editor_for_click.clone();
                let focus = focus_for_click.clone();
                window.defer(cx, move |window, cx| {
                    let doc_offset = if let Some(offset) = offset {
                        input.update(cx, |input, cx| {
                            input.set_selected_range(offset..offset, cx);
                        });
                        unit_start + offset
                    } else {
                        unit_start + input.read(cx).cursor()
                    };
                    if editor.read(cx).nvim_ready() {
                        editor.update(cx, |ed, cx| {
                            ed.set_nvim_cursor_at_offset(doc_offset, cx);
                        });
                        if !editor.read(cx).nvim_is_insert() {
                            window.focus(&focus, cx);
                        }
                    }
                });
            },
        )
        .absolute()
        .inset_0();
        field = field
            .child(gpui_kit::base::input::Textarea::new(&self.input))
            .child(presence::caret_layer(&self.input, self.caret_marks.clone()))
            .children(self.render_empty_line_nvim_cursor(cx))
            .child(click_resolver);
        let container = div().id("rendered-source").test_support().w_full();
        let content_parts = content_chain("rendered");
        let code_part = theme_parts::PartName::new("code-block");
        let code_bg = cx.theme().muted.opacity(0.45);
        let code_border = cx.theme().border;
        let (container, child) = match (&active_kind, style) {
            (
                Some(LiveUnitKind::CodeFenceOpen {
                    has_body,
                    has_close,
                    ..
                }),
                _,
            ) => (
                container
                    .mt(px(4.))
                    .pl_2()
                    .border_l_2()
                    .border_color(transparent_black()),
                div()
                    .w_full()
                    .px_3()
                    .pt(px(4.))
                    .rounded_t(cx.theme().radius)
                    .when(!has_body && !has_close, |this| {
                        this.pb(px(4.)).rounded_b(cx.theme().radius).border_b_1()
                    })
                    .bg(code_bg)
                    .border_t_1()
                    .border_l_1()
                    .border_r_1()
                    .border_color(code_border)
                    .child(field)
                    .into_any_element(),
            ),
            (
                Some(LiveUnitKind::CodeLine {
                    is_last_unclosed, ..
                }),
                _,
            ) => (
                container
                    .pl_2()
                    .border_l_2()
                    .border_color(transparent_black()),
                div()
                    .w_full()
                    .px_3()
                    .bg(code_bg)
                    .border_l_1()
                    .border_r_1()
                    .border_color(code_border)
                    .when(*is_last_unclosed, |this| {
                        this.pb(px(10.))
                            .mb(px(4.))
                            .rounded_b(cx.theme().radius)
                            .border_b_1()
                    })
                    .child(field)
                    .into_any_element(),
            ),
            (Some(LiveUnitKind::CodeFenceClose { .. }), _) => (
                container
                    .mb(px(4.))
                    .pl_2()
                    .border_l_2()
                    .border_color(transparent_black()),
                div()
                    .w_full()
                    .px_3()
                    .pb(px(4.))
                    .rounded_b(cx.theme().radius)
                    .bg(code_bg)
                    .border_b_1()
                    .border_l_1()
                    .border_r_1()
                    .border_color(code_border)
                    .child(field)
                    .into_any_element(),
            ),
            (_, ActiveBlockStyle::Code) => (
                container
                    .py(px(1.))
                    .pl_2()
                    .border_l_2()
                    .border_color(transparent_black()),
                div()
                    .w_full()
                    .px_3()
                    .py_2()
                    .rounded(cx.theme().radius)
                    .bg(code_bg)
                    .border_1()
                    .border_color(code_border)
                    .themed(&within(&content_parts, code_part), cx)
                    .child(field)
                    .into_any_element(),
            ),
            (_, ActiveBlockStyle::Quote) => (
                container
                    .py(px(1.))
                    .pl_3()
                    .border_l_2()
                    .border_color(cx.theme().muted_foreground.opacity(0.5)),
                field.into_any_element(),
            ),
            _ => {
                let source = value.as_ref();
                let preview_below = if super::preview::embeds_attachment(source) {
                    let view = match self.views.get(source) {
                        Some(view) => Some(view.clone()),
                        None => {
                            let (workspace, document) = {
                                let ed = self.editor.read(cx);
                                (ed.workspace(), ed.resource())
                            };
                            let created = B::markdown_view(
                                &self.backend,
                                value.clone(),
                                workspace,
                                window,
                                cx,
                            );
                            if let Some(view) = &created {
                                B::set_markdown_document(view, document, cx);
                                B::set_markdown_attachments(view, self.attachments.clone(), cx);
                                if let Ok(preview) =
                                    view.clone().downcast::<super::preview::Preview>()
                                {
                                    preview.update(cx, |preview, cx| preview.set_inline(true, cx));
                                }
                                self.views.insert(source.to_owned(), view.clone());
                            }
                            created
                        }
                    };
                    view.map(|view| view.into_any_element())
                } else {
                    None
                };
                (
                    container
                        .py(px(1.))
                        .pl_2()
                        .border_l_2()
                        .border_color(transparent_black()),
                    match preview_below {
                        Some(preview) => v_flex()
                            .w_full()
                            .gap_1()
                            .child(field)
                            .child(preview)
                            .into_any_element(),
                        None => field.into_any_element(),
                    },
                )
            }
        };
        let active_unit_idx = self.active.as_ref().and_then(|range| {
            self.units
                .iter()
                .position(|u| range.start >= u.range.start && range.start <= u.range.end)
        });
        container
            .on_drag_move(cx.listener(
                move |this, event: &DragMoveEvent<super::dragging::DraggedItem>, _, _| {
                    if let Some(idx) = active_unit_idx
                        && event.bounds.contains(&event.event.position)
                    {
                        this.drag_block = Some(idx);
                    }
                },
            ))
            .child(child)
            // Before the text field takes them: Enter, Tab, and Shift+Tab in
            // Markdown lists and quotes, as in the source.
            .capture_action(cx.listener(|this, action: &Enter, window, cx| {
                let nvim_non_insert =
                    this.editor.read(cx).nvim_ready() && !this.editor.read(cx).nvim_is_insert();
                if !nvim_non_insert
                    && !action.secondary
                    && !action.shift
                    && this.list_key(ListKey::Enter, window, cx)
                {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &IndentInline, window, cx| {
                let nvim_non_insert =
                    this.editor.read(cx).nvim_ready() && !this.editor.read(cx).nvim_is_insert();
                if !nvim_non_insert && this.list_key(ListKey::Indent, window, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &OutdentInline, window, cx| {
                let nvim_non_insert =
                    this.editor.read(cx).nvim_ready() && !this.editor.read(cx).nvim_is_insert();
                if !nvim_non_insert && this.list_key(ListKey::Outdent, window, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &Paste, window, cx| {
                let nvim_non_insert =
                    this.editor.read(cx).nvim_ready() && !this.editor.read(cx).nvim_is_insert();
                if nvim_non_insert || this.read_only {
                    return;
                }
                let at_offset = this
                    .active
                    .as_ref()
                    .map(|active| active.start + this.input.read(cx).cursor().min(active.len()));
                let handled = this.editor.update(cx, |editor, cx| {
                    editor.paste_clipboard_attachments(at_offset, window, cx)
                });
                if handled {
                    cx.stop_propagation();
                }
            }))
            .into_any_element()
    }

    /// Continues, ends, indents, or outdents the Markdown list item or quote
    /// at the caret of the block being edited (`shared::lists`).
    fn list_key(&mut self, key: ListKey, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.editor.read(cx).editable() {
            return false;
        }
        let handled = super::lists::apply(&self.input, key, window, cx);
        if handled {
            self.input_changed(window, cx);
        }
        handled
    }

    /// The index of the block that holds a byte offset of the text.
    pub fn block_index_at(&self, offset: usize) -> Option<usize> {
        block_at(&self.blocks, offset)
    }
}

/// Returns the last unit index hidden when `units[index]` (a heading or parent
/// list item) is folded, or `None` if it has no foldable children.
fn fold_end_index(units: &[LiveUnit], index: usize) -> Option<usize> {
    match units.get(index)?.kind {
        LiveUnitKind::Heading(level) => {
            let mut last = None;
            for (i, u) in units.iter().enumerate().skip(index + 1) {
                if let LiveUnitKind::Heading(other) = u.kind
                    && other <= level
                {
                    break;
                }
                last = Some(i);
            }
            last
        }
        LiveUnitKind::ListItem { indent, .. } => {
            let mut last_child = None;
            for (i, u) in units.iter().enumerate().skip(index + 1) {
                match u.kind {
                    LiveUnitKind::ListItem {
                        indent: child_indent,
                        ..
                    } if child_indent > indent => {
                        last_child = Some(i);
                    }
                    LiveUnitKind::Blank => {}
                    _ => break,
                }
            }
            last_child
        }
        _ => None,
    }
}

/// Extracts an excerpt of `body` for `![[Note]]`, `![[Note#Heading]]`, or
/// `![[Note#^block-id]]`.
fn extract_embed_excerpt(body: &str, heading: Option<&str>, block_id: Option<&str>) -> Vec<String> {
    let body = refmd_markdown::front_matter::split(body).1;
    if let Some(wanted_id) = block_id {
        for line in body.lines() {
            let (text, id) = super::rendered_markdown::split_trailing_block_id(line);
            if id == Some(wanted_id) {
                return vec![text.to_owned()];
            }
        }
        return Vec::new();
    }
    if let Some(wanted_heading) = heading {
        let wanted = wanted_heading.trim().to_ascii_lowercase();
        let mut collecting = false;
        let mut level_limit = 0usize;
        let mut out = Vec::new();
        for line in body.lines() {
            let trimmed = line.trim_start();
            let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
            let is_heading = (1..=6).contains(&hashes)
                && trimmed.as_bytes().get(hashes).is_some_and(|&b| b == b' ');
            if is_heading {
                let text = trimmed[hashes..].trim().to_ascii_lowercase();
                if collecting && hashes <= level_limit {
                    break;
                }
                if !collecting && text == wanted {
                    collecting = true;
                    level_limit = hashes;
                    continue;
                }
            }
            if collecting {
                out.push(line.to_owned());
                if out.len() >= 12 {
                    break;
                }
            }
        }
        return out;
    }
    body.lines()
        .filter(|l| !l.trim().is_empty())
        .take(12)
        .map(str::to_owned)
        .collect()
}

/// Slices block-relative syntax highlight spans to a single line's local byte
/// range within the block.
fn slice_code_highlights(
    spans: &[(Range<usize>, gpui_kit::HighlightStyle)],
    body_start: usize,
    line_range: &Range<usize>,
) -> Vec<(Range<usize>, gpui_kit::HighlightStyle)> {
    if line_range.is_empty() || line_range.start < body_start {
        return Vec::new();
    }
    let rel_start = line_range.start - body_start;
    let rel_end = line_range.end - body_start;
    spans
        .iter()
        .filter_map(|(r, style)| {
            let s = r.start.max(rel_start);
            let e = r.end.min(rel_end);
            (s < e).then(|| ((s - rel_start)..(e - rel_start), *style))
        })
        .collect()
}

/// Resolves a hovered inline link target (`refmd://items/...` or `[[Title]]` /
/// `[[Title#Heading]]`) to a canonical `refmd://items/{workspace}/{item}` URL
/// so `links::notify_document_hover` can open a page preview card.
fn resolve_hover_document_url(
    url: &str,
    workspace: super::model::ItemId,
    docs: &HashMap<String, super::model::ItemId>,
) -> Option<String> {
    if matches!(
        super::links::classify(url),
        super::links::LinkTarget::Document { .. }
    ) {
        return Some(url.to_owned());
    }
    if url.starts_with('#') || url.contains(':') {
        return None;
    }
    let title = url.split_once('#').map_or(url, |(t, _)| t).trim();
    if title.is_empty() {
        return None;
    }
    docs.get(&title.to_lowercase())
        .map(|id| super::links::document_link(workspace, *id))
}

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
}
