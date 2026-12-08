//! Rendered editing: the document drawn block by block as it reads, with the
//! Markdown of the block being edited shown as text in place.
//!
//! The text stays Markdown. The block under the caret is an ordinary text
//! field holding that block's Markdown, so typing, selection, undo, and input
//! methods behave as in the source editor; the other blocks are drawn
//! rendered. Edits go into the document's source editor, which saves them and
//! merges changes from others, and changes from others reach the rendered
//! blocks and the block being edited without moving its caret.

use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::input::{
    Enter, IndentInline, OutdentInline, Position, Textarea, TextareaState,
};
use gpui_kit::component::label::Label;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::text::{RangeHighlight, TaskToggleEvent, TextView, TextViewState};
use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::blocks::{Block, BlockKind, block_at, split};
use super::editor::{DocumentEditor, EditorEvent};
use super::lists::Key as ListKey;
use super::presence::{self, Caret};
use super::rendered_markdown::{
    ActiveBlockStyle, active_block_style, inline_decorations, toggle_inline_format,
};
use super::text::{line_and_column, map_offset};
use super::theme_parts::{self, Themed as _, block_part, content_chain, editor_chain, within};
use super::workbench::Hooks;
use crate::i18n::tr;

pub struct RenderedEditor<B: Hooks> {
    backend: Rc<B>,
    editor: Entity<DocumentEditor<B>>,
    /// The document's text as last read from or written to the source
    /// editor.
    text: String,
    blocks: Vec<Block>,
    /// The bytes of `text` that `input` holds, while a block is edited.
    active: Option<Range<usize>>,
    input: Entity<TextareaState>,
    /// The client's rendering of blocks, by their Markdown.
    views: HashMap<String, AnyView>,
    carets: Vec<Caret>,
    /// A change from others arrived while text was being composed.
    remote_waiting: bool,
    /// The interface's language its placeholder is worded in.
    language: Option<crate::i18n::Language>,
    /// The block edited last, which Enter edits again.
    last_block: usize,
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
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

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
                .placeholder(tr("editor.placeholder"))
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
            cx.subscribe_in(&editor, window, |this, _, event: &EditorEvent, window, cx| {
                if matches!(event, EditorEvent::NvimStateChanged) {
                    this.sync_nvim_state(window, cx);
                }
            }),
            // The caret moves without changing the text.
            cx.observe(&input, |_, _, cx| cx.notify()),
        ];
        let blocks = split(&text);
        let mut editor_view = Self {
            backend,
            editor,
            text,
            blocks,
            active: None,
            input,
            views: HashMap::new(),
            carets: Vec::new(),
            remote_waiting: false,
            language: None,
            last_block: 0,
            drag_block: None,
            marks: Vec::new(),
            plugin_marks: Vec::new(),
            caret_marks: Vec::new(),
            block_texts: HashMap::new(),
            focus,
            _subscriptions: subscriptions,
        };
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
            self.text = current;
            self.blocks = split(&self.text);
        }
        let doc_offset = super::nvim::nvim_pos_to_byte_offset(&self.text, line, col);
        let target_range = self
            .blocks
            .iter()
            .enumerate()
            .find(|(_, b)| doc_offset >= b.range.start && doc_offset <= b.range.end)
            .map(|(idx, b)| {
                self.last_block = idx;
                b.range.clone()
            })
            .unwrap_or(doc_offset..doc_offset);
        let local_caret = doc_offset.saturating_sub(target_range.start);
        let source = self.text[target_range.clone()].to_owned();
        let is_insert = matches!(
            mode,
            super::nvim::NvimMode::Insert | super::nvim::NvimMode::Replace
        );
        let was_focused = self.is_focused(window, cx)
            || self.editor.read(cx).body().focus_handle(cx).is_focused(window);

        self.active = Some(target_range);
        if !self.input.read(cx).is_composing() {
            let needs_value = self.input.read(cx).value().as_ref() != source.as_str();
            let needs_cursor = needs_value || !is_insert || self.input.read(cx).cursor() != local_caret;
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

    /// Shows the carets of others.
    pub fn set_carets(&mut self, carets: Vec<Caret>, cx: &mut Context<Self>) {
        if carets != self.carets {
            self.carets = carets;
            self.decorate(cx);
            cx.notify();
        }
    }

    /// This device's selection as character offsets of the document, while a
    /// block is edited.
    pub fn selection(&self, cx: &App) -> Option<(usize, usize)> {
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

    /// Edits a block as Markdown and places the caret near the window `point`
    /// where the user clicked.
    pub fn edit_block_at_point(
        &mut self,
        index: usize,
        point: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.edit_block(index, true, window, cx);
        let input = self.input.clone();
        let editor = self.editor.clone();
        let focus = self.focus.clone();
        let block_start = self.blocks.get(index).map_or(0, |b| b.range.start);
        let nvim_non_insert = editor.read(cx).nvim_ready() && !editor.read(cx).nvim_is_insert();
        if nvim_non_insert {
            window.focus(&focus, cx);
        }
        window.defer(cx, move |window, cx| {
            let hit = input.read(cx).hit_test(point);
            let mut doc_offset = block_start + input.read(cx).cursor();
            if let Some(gpui_kit::component::input::InputHit {
                area: gpui_kit::component::input::InputHitArea::Text { offset, .. },
                ..
            }) = hit
            {
                doc_offset = block_start + offset;
                input.update(cx, |input, cx| {
                    input.set_selected_range(offset..offset, cx);
                });
            }
            if editor.read(cx).nvim_ready() {
                editor.update(cx, |ed, cx| {
                    ed.set_nvim_cursor_at_offset(doc_offset, cx);
                });
                if !editor.read(cx).nvim_is_insert() {
                    window.focus(&focus, cx);
                }
            }
        });
    }

    /// Appends a new empty paragraph at the end of the document and starts
    /// editing it, as when clicking the empty canvas below the last block.
    pub fn append_block(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editor.read(cx).editable() {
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
            self.text = next.clone();
            self.blocks = split(&self.text);
            self.editor
                .update(cx, |editor, cx| editor.replace_text(next, window, cx));
        }
        let end = self.text.len();
        self.last_block = self.blocks.len();
        self.edit_range(end..end, true, window, cx);
    }

    /// Toggles a task list checkbox (`[ ]` <-> `[x]`) directly in a rendered
    /// block without entering raw Markdown edit mode.
    fn toggle_task(
        &mut self,
        block_start: usize,
        event: &TaskToggleEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.editor.read(cx).editable() {
            return;
        }
        let marker = event.marker_range();
        let from = block_start + marker.start;
        let to = block_start + marker.end;
        if to > self.text.len() || !self.text.is_char_boundary(from) || !self.text.is_char_boundary(to) {
            return;
        }
        let replacement = if event.checked() { "[x]" } else { "[ ]" };
        let mut next = String::with_capacity(self.text.len());
        next.push_str(&self.text[..from]);
        next.push_str(replacement);
        next.push_str(&self.text[to..]);
        self.text = next.clone();
        self.blocks = split(&self.text);
        self.editor
            .update(cx, |editor, cx| editor.replace_text(next, window, cx));
        cx.notify();
    }

    /// Wraps or unwraps the current selection in the active block with an
    /// inline Markdown delimiter (`**`, `*`, `~~`, `` ` ``).
    pub fn toggle_format(
        &mut self,
        marker: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.active.is_none() || !self.editor.read(cx).editable() {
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
        let edited = self
            .active
            .as_ref()
            .and_then(|range| self.block_index_at(range.start));
        match self.drag_block.take() {
            // In the edited block, where in its text.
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
            Some(index) => self.edit_block(index, true, window, cx),
            None => {}
        }
    }

    /// Edits the block edited last again, from the keyboard.
    pub fn resume(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let index = self.last_block.min(self.blocks.len().saturating_sub(1));
        self.edit_block(index, true, window, cx);
    }

    fn edit_range(
        &mut self,
        range: Range<usize>,
        at_end: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A document this device may not change is only read here.
        if !self.editor.read(cx).editable() {
            return;
        }
        let source = self.text[range.clone()].to_owned();
        self.active = Some(range);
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
        if self.text.trim().is_empty() {
            return;
        }
        self.active = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Moves to the block above or below when the caret leaves the edited
    /// block's first or last line, preserving the horizontal column; returns
    /// whether it moved.
    pub fn navigate(&mut self, up: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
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
        let col_chars = if up {
            value[..cursor].chars().count()
        } else {
            let line_start = value[..cursor].rfind('\n').map_or(0, |i| i + 1);
            value[line_start..cursor].chars().count()
        };
        let next = if up {
            self.blocks
                .iter()
                .rposition(|block| block.range.end <= active.start)
        } else {
            self.blocks.iter().position(|block| {
                block.range.start >= active.end && block.range.start > active.start
            })
        };
        let Some(index) = next else {
            return false;
        };
        let range = self.blocks[index].range.clone();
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
        true
    }

    /// Moves to the previous block when pressing Left at offset 0, or the next
    /// block when pressing Right at the end of the active block.
    pub fn navigate_horizontal(
        &mut self,
        left: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(active) = self.active.clone() else {
            return false;
        };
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
        if left && cursor == 0 {
            if let Some(prev) = self
                .blocks
                .iter()
                .rposition(|block| block.range.end <= active.start)
            {
                self.edit_block(prev, true, window, cx);
                return true;
            }
        } else if !left
            && cursor == len
            && let Some(next) = self.blocks.iter().position(|block| {
                block.range.start >= active.end && block.range.start > active.start
            })
        {
            self.edit_block(next, false, window, cx);
            return true;
        }
        false
    }

    /// Merges the active block with the previous block when Backspace is
    /// pressed at offset 0.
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
            .blocks
            .iter()
            .rposition(|block| block.range.end <= active.start)
        else {
            return false;
        };
        let prev = self.blocks[prev_idx].clone();
        if prev.kind == BlockKind::FrontMatter {
            return false;
        }
        let join_caret = prev.range.len();
        let mut next = String::with_capacity(self.text.len());
        next.push_str(&self.text[..prev.range.end]);
        next.push_str(&value);
        next.push_str(&self.text[active.end..]);
        let new_end = prev.range.end + value.len();
        self.text = next.clone();
        self.blocks = split(&self.text);
        self.editor
            .update(cx, |editor, cx| editor.replace_text(next, window, cx));
        self.last_block = prev_idx;
        self.edit_range_at(prev.range.start..new_end, join_caret, window, cx);
        true
    }

    /// Merges the active block with the next block when Delete is pressed at
    /// the end of the active block.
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
        let Some(next_idx) = self.blocks.iter().position(|block| {
            block.range.start >= active.end && block.range.start > active.start
        }) else {
            return false;
        };
        let next_block = self.blocks[next_idx].clone();
        let join_caret = value.len();
        let mut next = String::with_capacity(self.text.len());
        next.push_str(&self.text[..active.start]);
        next.push_str(&value);
        next.push_str(&self.text[next_block.range.start..]);
        let new_end = active.start + value.len() + next_block.range.len();
        self.text = next.clone();
        self.blocks = split(&self.text);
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
        self.active = Some(range);
        self.input.update(cx, |input, cx| {
            input.set_value(source.clone(), window, cx);
            let (line, column) = line_and_column(&source, caret);
            input.set_cursor_position(Position::new(line, column), window, cx);
            input.focus(window, cx);
        });
        self.decorate(cx);
        cx.notify();
    }

    pub(crate) fn input_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(range) = self.active.clone() else {
            return;
        };
        let value = self.input.read(cx).value().to_string();
        if self.text[range.clone()] == value {
            return;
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
        self.active = Some(start..end);
        self.text = text.clone();
        self.blocks = split(&self.text);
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
        self.decorate(cx);
        cx.notify();
    }

    /// Releases completed blocks back to rendered view as soon as the user
    /// creates a blank line (or presses Enter after a heading) inside the
    /// active block, matching Obsidian's Live Preview.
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
        if composing {
            return;
        }
        let cursor = cursor.min(value.len());
        let doc_cursor = active.start + cursor;

        let overlapping: Vec<&Block> = self
            .blocks
            .iter()
            .filter(|b| {
                b.range.start < active.end.max(active.start + 1) && b.range.end >= active.start
            })
            .collect();

        // Fenced code blocks and YAML front matter legitimately contain blank
        // lines, so never split them automatically.
        if overlapping
            .iter()
            .any(|b| matches!(b.kind, BlockKind::Code { .. } | BlockKind::FrontMatter))
        {
            return;
        }

        // Case 1: Single-line Heading followed by Enter (`# Title\n`).
        if overlapping.len() == 1
            && overlapping[0].kind == BlockKind::Heading
            && value.ends_with('\n')
            && cursor == value.len()
        {
            let heading_end = overlapping[0].range.end;
            // Ensure a blank line separates the heading from the new paragraph.
            let after_end = active.end;
            let needs_extra_nl = !self.text[after_end..].starts_with('\n');
            if needs_extra_nl {
                let mut next = String::with_capacity(self.text.len() + 1);
                next.push_str(&self.text[..after_end]);
                next.push('\n');
                next.push_str(&self.text[after_end..]);
                self.text = next.clone();
                self.blocks = split(&self.text);
                self.editor
                    .update(cx, |editor, cx| editor.replace_text(next, window, cx));
            }
            let new_pos = (heading_end + 2).min(self.text.len());
            self.edit_range_at(new_pos..new_pos, 0, window, cx);
            return;
        }

        // Case 2: Blank line typed at the end of a non-empty paragraph/quote
        // (`Para\n\n`). Lists keep their input active on trailing `\n\n` so
        // loose list items and immediate undo after ending a list still work;
        // once a new non-list block is typed after it, Case 3 splits cleanly.
        if overlapping.len() == 1
            && overlapping[0].kind != BlockKind::List
            && value.ends_with("\n\n")
            && cursor == value.len()
            && !value.trim().is_empty()
        {
            self.edit_range_at(doc_cursor..doc_cursor, 0, window, cx);
            return;
        }

        // Case 3: Active range now spans 2+ blocks -> keep only the block
        // containing the caret (or an empty active range if in the blank gap).
        if overlapping.len() >= 2 {
            let target = overlapping
                .iter()
                .find(|b| doc_cursor >= b.range.start && doc_cursor <= b.range.end)
                .map(|b| b.range.clone());
            match target {
                Some(range) => {
                    let caret = doc_cursor.saturating_sub(range.start);
                    self.edit_range_at(range, caret, window, cx);
                }
                None => {
                    self.edit_range_at(doc_cursor..doc_cursor, 0, window, cx);
                }
            }
        }
    }

    /// Takes in the source editor's text after changes from others.
    fn sync_from_source(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.editor.read(cx).body().read(cx).value().to_string();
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
        if let Some(active) = self.active.clone() {
            let start = boundary(&current, map_offset(&self.text, &current, active.start));
            let end = boundary(&current, map_offset(&self.text, &current, active.end)).max(start);
            let source = current[start..end].to_owned();
            let value = self.input.read(cx).value().to_string();
            if source != value {
                let caret = map_offset(&value, &source, self.input.read(cx).cursor());
                let focused = self.input.focus_handle(cx).is_focused(window);
                self.input.update(cx, |input, cx| {
                    input.set_value(source.clone(), window, cx);
                    if focused {
                        let (line, column) = line_and_column(&source, caret);
                        input.set_cursor_position(Position::new(line, column), window, cx);
                    }
                });
            }
            self.active = Some(start..end);
        }
        self.text = current;
        self.blocks = split(&self.text);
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
                let mut decorations = inline_decorations(&source, cx);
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
                        for doc_range in
                            super::nvim::visual_byte_ranges(&self.text, mode, sel)
                        {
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
                Vec::new()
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

    fn render_block(
        &mut self,
        index: usize,
        block: &Block,
        char_range: (usize, usize),
        workspace: super::model::ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let editable = self.editor.read(cx).editable();
        let source = self.text[block.range.clone()].to_owned();
        let (start, end) = char_range;
        let here: Vec<Caret> = self
            .carets
            .iter()
            .filter(|caret| (start..=end).contains(&caret.head))
            .cloned()
            .collect();
        let view = match self.views.get(&source) {
            Some(view) => Some(view.clone()),
            None if !B::renders_block(&source) => None,
            None => {
                let created =
                    B::markdown_view(&self.backend, source.clone().into(), workspace, window, cx);
                if let Some(view) = &created {
                    // One block among the others, lined up with them.
                    if let Ok(preview) = view.clone().downcast::<super::preview::Preview>() {
                        preview.update(cx, |preview, cx| preview.set_inline(true, cx));
                    }
                    self.views.insert(source.clone(), view.clone());
                }
                created
            }
        };
        let part = block_part(block, &source, view.is_some());
        let content_parts = content_chain("rendered");
        let properties = (block.kind == BlockKind::FrontMatter)
            .then(|| super::properties::render(&source, true, cx))
            .flatten();
        let block_start = block.range.start;
        let this_for_task = cx.entity().downgrade();
        let content = match (properties, view) {
            (Some(properties), _) => properties,
            (None, Some(view)) => view.into_any_element(),
            (None, None) => {
                let tv = super::links::guard(TextView::new(&self.block_text(
                    index,
                    &source,
                    &block.range,
                    cx,
                )));
                let tv = if editable {
                    tv.on_task_toggle(move |event, window, cx| {
                        let event = event.clone();
                        this_for_task
                            .update(cx, |this, cx| {
                                this.toggle_task(block_start, &event, window, cx)
                            })
                            .ok();
                    })
                } else {
                    tv
                };
                theme_parts::text_view(tv, &content_parts, cx).into_any_element()
            }
        };
        let border = here
            .first()
            .map(|caret| presence::color(caret.color, cx))
            .unwrap_or(transparent_black());
        let nvim_selected = {
            let ed = self.editor.read(cx);
            if ed.nvim_ready()
                && let Some(sel) = ed.nvim_state().selection
            {
                super::nvim::visual_byte_ranges(&self.text, ed.nvim_state().mode, sel)
                    .into_iter()
                    .any(|r| r.start < block.range.end && r.end > block.range.start)
            } else {
                false
            }
        };
        let visual_bg = cx.theme().primary.opacity(0.18);
        h_flex()
            .id(ElementId::NamedInteger(
                "rendered-block".into(),
                index as u64,
            ))
            .test_support()
            .w_full()
            .items_start()
            .gap_2()
            .pl_2()
            .border_l_2()
            .border_color(border)
            .rounded(cx.theme().radius)
            .when(nvim_selected, |this| this.bg(visual_bg))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.edit_block_at_point(index, event.position(), window, cx);
            }))
            // A document dragged over the block is linked at its end.
            .on_drag_move(cx.listener(
                move |this, event: &DragMoveEvent<super::dragging::DraggedItem>, _, _| {
                    if event.bounds.contains(&event.event.position) {
                        this.drag_block = Some(index);
                    }
                },
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .themed(&within(&content_parts, part), cx)
                    .child(content),
            )
            .when(!here.is_empty(), |row| {
                row.child(v_flex().children(here.iter().map(|caret| {
                    Label::new(caret.name.clone())
                        .text_xs()
                        .text_color(presence::color(caret.color, cx))
                })))
            })
            .into_any_element()
    }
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

/// Computes `(start_char, end_char)` for every block in a single O(N) pass over
/// `text`, avoiding quadratic `char_offset` rescans on long documents.
fn block_char_ranges(text: &str, blocks: &[Block]) -> Vec<(usize, usize)> {
    let mut out = Vec::with_capacity(blocks.len());
    let mut byte_pos = 0usize;
    let mut char_pos = 0usize;
    for block in blocks {
        let s = block.range.start.min(text.len());
        let e = block.range.end.min(text.len());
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

impl<B: Hooks> Render for RenderedEditor<B> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.editor.read(cx).is_pending() {
            return div()
                .id("rendered-editor")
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
                );
        }
        let workspace = self.editor.read(cx).workspace();
        let editable = self.editor.read(cx).editable();
        let blocks = self.blocks.clone();
        let char_ranges = block_char_ranges(&self.text, &blocks);
        let mut children: Vec<AnyElement> = Vec::new();
        let mut input_shown = false;
        let active = self.active.clone();
        for (index, block) in blocks.iter().enumerate() {
            let overlaps = active.as_ref().is_some_and(|active| {
                block.range.start < active.end.max(active.start + 1)
                    && block.range.end >= active.start
            });
            if overlaps {
                if !input_shown {
                    children.push(self.render_input(cx));
                    input_shown = true;
                }
                continue;
            }
            if let Some(active) = &active
                && !input_shown
                && block.range.start >= active.end
            {
                children.push(self.render_input(cx));
                input_shown = true;
            }
            children.push(self.render_block(
                index,
                block,
                char_ranges[index],
                workspace,
                window,
                cx,
            ));
        }
        if active.is_some() && !input_shown {
            children.push(self.render_input(cx));
        }
        // Views of blocks that are gone are dropped.
        let sources: std::collections::HashSet<&str> = blocks
            .iter()
            .map(|block| &self.text[block.range.clone()])
            .collect();
        self.views
            .retain(|source, _| sources.contains(source.as_str()));
        // The placeholders follow the interface's language: this view's,
        // and those of the document's title and text it shows.
        let language = crate::i18n::current();
        if self.language != Some(language) {
            self.language = Some(language);
            self.input.update(cx, |input, cx| {
                input.set_placeholder(tr("editor.placeholder"), window, cx)
            });
            self.editor
                .update(cx, |editor, cx| editor.follow_language(window, cx));
        }
        let empty = self.blocks.is_empty() && active.is_none();
        let title = self.editor.read(cx).title_input().clone();
        let editor = self.editor.clone();
        div()
            .id("rendered-editor")
            .key_context("RenderedEditor")
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.handle_nvim_key(event, window, cx);
            }))
            .relative()
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .items_center()
            .themed(&editor_chain("rendered"), cx)
            .child(
                v_flex()
                    .w_full()
                    .min_h_full()
                    .max_w(rems(super::panes::READABLE))
                    .px_8()
                    .pt_8()
                    .pb_16()
                    .gap_2()
                    .themed(&content_chain("rendered"), cx)
                    .when(!editable, |this| {
                        this.child(super::editor::read_only_notice(cx))
                    })
                    // The title above the text, as its first heading: Enter
                    // in it goes on to the text's first block.
                    .child(
                        div()
                            .pb_1()
                            .capture_action(cx.listener(move |this, action: &Enter, window, cx| {
                                if action.secondary || title.read(cx).is_composing() {
                                    return;
                                }
                                cx.stop_propagation();
                                editor.update(cx, |editor, cx| editor.save_now(cx));
                                let end = this.blocks.first().map_or(0, |block| block.range.end);
                                this.edit_range(0..end, false, window, cx);
                            }))
                            .child(super::editor::title_field(
                                self.editor.read(cx).title_input(),
                                editable,
                            )),
                    )
                    .children(children)
                    .when(empty, |this| {
                        this.child(
                            Label::new(tr("rendered.empty"))
                                .text_color(cx.theme().muted_foreground),
                        )
                    })
                    // Empty canvas below the last block: clicking it appends a
                    // new paragraph and starts editing immediately, like Obsidian.
                    .when(editable, |this| {
                        this.child(
                            div()
                                .id("rendered-canvas-tail")
                                .flex_1()
                                .min_h(rems(8.))
                                .w_full()
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.append_block(window, cx);
                                })),
                        )
                    }),
            )
            .when(empty, |this| {
                this.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        let end = this.text.len();
                        this.edit_range(0..end, true, window, cx)
                    }),
                )
            })
            .children(self.editor.read(cx).render_nvim_cmdline(cx))
    }
}

impl<B: Hooks> RenderedEditor<B> {
    fn render_input(&self, cx: &mut Context<Self>) -> AnyElement {
        let value = self.input.read(cx).value();
        let style = active_block_style(value.as_ref());
        let mono = cx.theme().mono_font_family.clone();
        let mut textarea = Textarea::new(&self.input)
            .accessibility_id("rendered-source")
            .readonly(!self.editor.read(cx).editable())
            .appearance(false)
            .aria_label(tr("rendered.block_source"));
        textarea = match style {
            ActiveBlockStyle::Heading(1) => {
                textarea.text_size(rems(1.75)).font_weight(FontWeight::BOLD)
            }
            ActiveBlockStyle::Heading(2) => {
                textarea.text_size(rems(1.4)).font_weight(FontWeight::BOLD)
            }
            ActiveBlockStyle::Heading(3) => textarea
                .text_size(rems(1.18))
                .font_weight(FontWeight::SEMIBOLD),
            ActiveBlockStyle::Heading(_) => textarea
                .text_size(rems(1.05))
                .font_weight(FontWeight::SEMIBOLD),
            ActiveBlockStyle::Code | ActiveBlockStyle::Table => {
                textarea.font_family(mono).text_sm()
            }
            ActiveBlockStyle::Quote | ActiveBlockStyle::Body => textarea,
        };
        let mut container = div().id("rendered-source").w_full();
        container = match style {
            ActiveBlockStyle::Code => container
                .px_3()
                .py_2()
                .rounded(cx.theme().radius)
                .bg(cx.theme().muted.opacity(0.45))
                .border_1()
                .border_color(cx.theme().border),
            ActiveBlockStyle::Quote => container
                .pl_3()
                .border_l_2()
                .border_color(cx.theme().muted_foreground.opacity(0.5)),
            _ => container.pl_2().border_l_2().border_color(transparent_black()),
        };
        container
            .child(
                div()
                    .relative()
                    .child(textarea)
                    .child(presence::caret_layer(&self.input, self.caret_marks.clone())),
            )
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

#[cfg(test)]
mod tests {
    use super::rebase;

    #[test]
    fn local_edits_apply_on_top_of_others() {
        assert_eq!(
            rebase("# A\n\nbody", "# A\n\nbody text", "# A!\n\nbody"),
            "# A!\n\nbody text"
        );
        assert_eq!(rebase("same", "same", "other"), "other");
    }
}
