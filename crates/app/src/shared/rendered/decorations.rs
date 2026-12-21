//! Code-block syntax highlighting cache, active-block decorations (presence,
//! comments, plugins, Neovim), and inline plugin renders for [`RenderedEditor`].

use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::*;

use super::helpers::slice_code_highlights;
use super::{CodeBlockHighlights, RenderedEditor, comment_mark};
use crate::shared::presence;
use crate::shared::rendered_markdown::{
    LiveUnitKind, frontmatter_line_decorations, inline_decorations, table_line_decorations,
};
use crate::shared::workbench::Hooks;

impl<B: Hooks> RenderedEditor<B> {
    /// Start byte offset of the fenced code block containing the active line,
    /// if the caret is currently on any line of a normal fenced code block.
    pub(super) fn active_code_block_start(&self) -> Option<usize> {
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
        let spans = crate::shared::code_colors::highlight_code_block(
            language,
            &self.text[body_start..body_end],
            cx,
        );
        slice_code_highlights(&spans, body_start, line_range)
    }

    /// Returns cached syntax-highlighted spans for fenced code blocks,
    /// recomputing only when the document text or active theme changes.
    pub(super) fn compute_code_block_highlights(&mut self, cx: &App) -> Rc<CodeBlockHighlights> {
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
                    let spans = crate::shared::code_colors::highlight_code_block(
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

    /// Draws over the block being edited: others' carets, plugins'
    /// decorations, and the ranges comments are on.
    pub(super) fn decorate(&mut self, cx: &mut Context<Self>) {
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
                            crate::shared::comments::byte_range(&source, &(from..to)),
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
                            crate::shared::nvim::nvim_pos_to_byte_offset(&self.text, line, col);
                        for doc_range in crate::shared::nvim::search_match_byte_ranges(
                            &self.text,
                            &search_matches,
                        ) {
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
                        for doc_range in
                            crate::shared::nvim::visual_byte_ranges(&self.text, mode, sel)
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
                    if !matches!(mode, crate::shared::nvim::NvimMode::Insert)
                        && let Some(doc_range) =
                            crate::shared::nvim::block_cursor_byte_range(&self.text, line, col)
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
    pub fn set_marks(&mut self, marks: Vec<crate::shared::comments::Mark>, cx: &mut Context<Self>) {
        if self.marks != marks {
            self.marks = marks;
            self.decorate(cx);
            cx.notify();
        }
    }

    /// The comment marks, for tests.
    #[cfg(test)]
    pub fn marks(&self) -> &[crate::shared::comments::Mark] {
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
        host: Option<crate::shared::plugins::Host>,
        workbench: Option<WeakEntity<crate::shared::workbench::Workbench<B>>>,
        document: String,
        text: String,
        renders: Vec<(
            Range<usize>,
            crate::shared::plugins::editor_ext::InlineRender,
        )>,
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
}
