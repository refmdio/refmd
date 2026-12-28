//! Code-block syntax highlighting cache, active-block decorations (presence,
//! comments, plugins, Neovim), and inline plugin renders for [`RenderedEditor`].

use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::*;

use super::helpers::{hash_code_block, slice_code_highlights};
use super::{CodeSpans, RenderedEditor, comment_mark};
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
    /// fenced code block starting at `block_start` in `O(log N + block_lines)`.
    pub(super) fn code_block_body(&self, block_start: usize) -> String {
        let start_idx = self.units.partition_point(|u| u.range.start < block_start);
        let mut lines = Vec::new();
        for unit in &self.units[start_idx..] {
            match unit.kind {
                LiveUnitKind::CodeFenceOpen {
                    block_start: bs, ..
                } if bs == block_start => {}
                LiveUnitKind::CodeLine {
                    block_start: bs, ..
                } if bs == block_start => {
                    if unit.range.end <= self.text.len() {
                        lines.push(&self.text[unit.range.clone()]);
                    }
                }
                _ => break,
            }
        }
        lines.join("\n")
    }

    /// Computes syntax highlights for a single `CodeLine` using the lazy
    /// per-block highlight cache and slicing to `line_range`.
    fn code_line_highlights(
        &mut self,
        block_start: usize,
        line_range: &Range<usize>,
        cx: &App,
    ) -> Vec<(Range<usize>, gpui_kit::HighlightStyle)> {
        if line_range.is_empty() {
            return Vec::new();
        }
        self.code_block_highlights_for(block_start, cx)
            .map(|(body_start, spans)| slice_code_highlights(&spans, body_start, line_range))
            .unwrap_or_default()
    }

    /// Lazily resolves and caches syntax-highlighted spans for ONE fenced code
    /// block starting at `block_start`, reusing untouched blocks in `O(1)` via
    /// `(language, block_body)` caching and never scanning off-screen blocks.
    pub(super) fn code_block_highlights_for(
        &mut self,
        block_start: usize,
        cx: &App,
    ) -> Option<(usize, CodeSpans)> {
        let is_dark = cx.theme().is_dark();
        let theme_name: SharedString = cx.theme().highlight_theme.name.clone().into();
        let cache_valid = matches!(
            &self.code_highlights_cache,
            Some((cached_ver, cached_dark, cached_theme, _))
                if *cached_ver == self.text_version
                    && *cached_dark == is_dark
                    && *cached_theme == theme_name
        );
        if !cache_valid {
            self.code_highlights_cache = Some((
                self.text_version,
                is_dark,
                theme_name.clone(),
                HashMap::new(),
            ));
        }
        if self.per_block_highlights.is_dark != is_dark
            || self.per_block_highlights.theme_name != theme_name
        {
            self.per_block_highlights.is_dark = is_dark;
            self.per_block_highlights.theme_name = theme_name;
            self.per_block_highlights.entries.clear();
        }

        if let Some((_, _, _, resolved_map)) = &self.code_highlights_cache
            && let Some(cached) = resolved_map.get(&block_start)
        {
            return cached.as_ref().map(|(bs, spans)| (*bs, Rc::clone(spans)));
        }

        let mut start_idx = self.units.partition_point(|u| u.range.start < block_start);
        while start_idx < self.units.len() && self.units[start_idx].range.start == block_start {
            if matches!(
                self.units[start_idx].kind,
                LiveUnitKind::CodeFenceOpen {
                    block_start: bs, ..
                } if bs == block_start
            ) {
                break;
            }
            start_idx += 1;
        }

        let resolved = if let Some(LiveUnitKind::CodeFenceOpen {
            block_start: bs,
            language,
            ..
        }) = self.units.get(start_idx).map(|u| &u.kind)
            && *bs == block_start
            && !language.is_empty()
        {
            let mut body_start = None;
            let mut body_end = 0;
            for unit in &self.units[start_idx + 1..] {
                if let LiveUnitKind::CodeLine {
                    block_start: line_bs,
                    ..
                } = unit.kind
                    && line_bs == block_start
                {
                    if body_start.is_none() {
                        body_start = Some(unit.range.start);
                    }
                    body_end = unit.range.end;
                } else {
                    break;
                }
            }
            if let Some(body_start) = body_start
                && body_end <= self.text.len()
                && body_start < body_end
            {
                let body_slice = &self.text[body_start..body_end];
                let key = hash_code_block(language, body_slice);
                let spans = if let Some((cached_lang, cached_body, cached_spans)) =
                    self.per_block_highlights.entries.get(&key)
                    && cached_lang == language
                    && cached_body == body_slice
                {
                    Rc::clone(cached_spans)
                } else {
                    if self.per_block_highlights.entries.len() >= 512 {
                        self.per_block_highlights.entries.clear();
                    }
                    let computed = Rc::new(crate::shared::code_colors::highlight_code_block(
                        language, body_slice, cx,
                    ));
                    self.per_block_highlights.entries.insert(
                        key,
                        (
                            language.clone(),
                            body_slice.to_owned(),
                            Rc::clone(&computed),
                        ),
                    );
                    computed
                };
                Some((body_start, spans))
            } else {
                None
            }
        } else {
            None
        };

        if let Some((_, _, _, resolved_map)) = &mut self.code_highlights_cache {
            resolved_map.insert(
                block_start,
                resolved.as_ref().map(|(bs, spans)| (*bs, Rc::clone(spans))),
            );
        }
        resolved
    }

    /// Draws over the block being edited: others' carets, plugins'
    /// decorations, and the ranges comments are on.
    pub(super) fn decorate(&mut self, cx: &mut Context<Self>) {
        let decorations = match self.active.clone() {
            Some(active) => {
                let source = self.input.read(cx).value().to_string();
                let start = if self.carets.is_empty() && self.marks.is_empty() {
                    0
                } else {
                    presence::char_offset(&self.text, active.start)
                };
                self.caret_marks = if self.carets.is_empty() {
                    Vec::new()
                } else {
                    presence::caret_marks(&source, start, &self.carets, cx)
                };
                let active_kind = self.active_unit().map(|u| u.kind.clone());
                let mut decorations = match &active_kind {
                    Some(LiveUnitKind::CodeLine { block_start, .. }) => self
                        .code_line_highlights(*block_start, &active, cx)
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
                                crate::shared::nvim::cursor_highlight(mode, cx),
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
        self.sync_live_tokens(cx);
    }

    /// Marks the ranges comments are on, in characters of the document.
    pub fn set_marks(&mut self, marks: Vec<crate::shared::comments::Mark>, cx: &mut Context<Self>) {
        if self.marks != marks {
            self.marks = marks;
            self.bump_ui_revision();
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
            self.bump_ui_revision();
            cx.notify();
        }
    }
}
