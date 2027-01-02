//! Keystroke interception and embedded Neovim synchronization for [`RenderedEditor`].

use gpui_kit::component::input::Position;
use gpui_kit::*;

use super::RenderedEditor;
use super::helpers::*;
use crate::shared::rendered_markdown::{LiveUnitKind, parse_gfm_table};
use crate::shared::text::{line_and_column, map_offset};
use crate::shared::workbench::Hooks;

impl<B: Hooks> RenderedEditor<B> {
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
            if !self.is_focused(window, cx) {
                return false;
            }
            let plain = keystroke.modifiers == Modifiers::default();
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
                        return self.extend_selection_vertical(keystroke.key == "up", window, cx);
                    }
                    "left" | "right" => {
                        return self.extend_selection_horizontal(
                            keystroke.key == "left",
                            window,
                            cx,
                        );
                    }
                    "home" | "end" => {
                        return self.extend_selection_line_edge(
                            keystroke.key == "home",
                            window,
                            cx,
                        );
                    }
                    _ => {}
                }
            }
            if self.has_doc_selection() {
                if secondary && keystroke.key == "c" {
                    return self.copy_doc_selection(cx);
                }
                if plain && keystroke.key == "escape" {
                    self.doc_selection = None;
                    cx.notify();
                    return true;
                }
            }
            return false;
        }
        if self.handle_title_keystroke(keystroke, window, cx) {
            return true;
        }
        if self.props_input.focus_handle(cx).is_focused(window)
            || (self.focus.is_focused(window)
                && matches!(
                    self.props_edit,
                    Some(super::ActivePropEdit::Checkbox { .. })
                ))
        {
            return self.handle_prop_input_keystroke(keystroke, window, cx);
        }
        let plain = keystroke.modifiers == Modifiers::default();
        // Mouse-created `doc_selection` remains copyable / dismissible even
        // when Neovim mode is active.
        if nvim_enabled && self.has_doc_selection() && self.is_focused(window, cx) {
            let secondary = keystroke.modifiers.secondary(cx)
                && !keystroke.modifiers.alt
                && !keystroke.modifiers.shift;
            if secondary && keystroke.key == "c" {
                return self.copy_doc_selection(cx);
            }
            if plain && keystroke.key == "escape" {
                self.doc_selection = None;
                cx.notify();
                return true;
            }
        }
        // Cross-line selection handling in Rendered/Source mode (when Neovim is off).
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
                    "home" | "end" => {
                        let to_start = keystroke.key == "home";
                        if self.extend_selection_line_edge(to_start, window, cx) {
                            return true;
                        }
                        if to_start && self.handle_prefix_boundary_key("shift-home", window, cx) {
                            return true;
                        }
                    }
                    "pageup" | "pagedown"
                        if self.navigate_page(keystroke.key == "pageup", true, window, cx) =>
                    {
                        return true;
                    }
                    _ => {}
                }
            }
            if self.handle_document_nav_key(keystroke, true, window, cx) {
                return true;
            }
            if self.has_doc_selection() {
                if secondary {
                    match keystroke.key.as_str() {
                        "c" => return self.copy_doc_selection(cx),
                        "x" => return self.replace_doc_selection("", true, window, cx),
                        "v" => return self.paste_over_doc_selection(window, cx),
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
                if matches!(keystroke.key.as_str(), "left" | "right" | "home" | "end") {
                    self.preferred_x = None;
                    self.preferred_col = None;
                }
                if self.handle_document_nav_key(keystroke, false, window, cx) {
                    return true;
                }
                let cmd_only = keystroke.modifiers.platform
                    && !keystroke.modifiers.shift
                    && !keystroke.modifiers.control
                    && !keystroke.modifiers.alt;
                if cmd_only
                    && keystroke.key == "left"
                    && self.handle_prefix_boundary_key("home", window, cx)
                {
                    return true;
                }
                match (plain, keystroke.key.as_str()) {
                    (true, "up" | "down") => {
                        let up = keystroke.key == "up";
                        return self.navigate(up, window, cx);
                    }
                    (true, "left") => {
                        if self.handle_prefix_boundary_key("left", window, cx) {
                            return true;
                        }
                        return self.navigate_horizontal(true, window, cx);
                    }
                    (true, "right") => {
                        return self.navigate_horizontal(false, window, cx);
                    }
                    (true, "backspace") => {
                        if self.handle_prefix_boundary_key("backspace", window, cx) {
                            return true;
                        }
                        return self.merge_backward(window, cx);
                    }
                    (true, "home") => {
                        if self.handle_prefix_boundary_key("home", window, cx) {
                            return true;
                        }
                    }
                    (true, "end") => {
                        if self.handle_prefix_boundary_key("end", window, cx) {
                            return true;
                        }
                    }
                    (true, "pageup" | "pagedown") => {
                        return self.navigate_page(keystroke.key == "pageup", false, window, cx);
                    }
                    (true, "delete") => return self.merge_forward(window, cx),
                    (true, "escape") if !nvim_enabled => {
                        if self.display_mode.is_source() {
                            self.doc_selection = None;
                            let title = self.editor.read(cx).title_input().clone();
                            title.update(cx, |title, cx| title.focus(window, cx));
                            cx.notify();
                        } else {
                            self.stop_editing(window, cx);
                        }
                        return true;
                    }
                    _ => {}
                }
            }
        }
        if !nvim_enabled && plain && keystroke.key == "escape" && self.focus.is_focused(window) {
            window.focus_prev(cx);
            return true;
        }
        false
    }

    /// Handles document-wide jump (`Ctrl+Home`/`Ctrl+End` or macOS
    /// `Cmd+Up`/`Cmd+Down`), viewport paging (`PageUp`/`PageDown`), and
    /// cross-line word movement/selection/deletion (`Ctrl+Left`/`Right`/
    /// `Backspace`/`Delete` or macOS `Alt+...`).
    fn handle_document_nav_key(
        &mut self,
        keystroke: &Keystroke,
        allow_selection: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let plain = keystroke.modifiers == Modifiers::default();
        if plain
            && matches!(keystroke.key.as_str(), "pageup" | "pagedown")
            && self.navigate_page(keystroke.key == "pageup", false, window, cx)
        {
            return true;
        }
        let extend = keystroke.modifiers.shift;
        if extend && !allow_selection {
            return false;
        }
        let doc_edge_mod = if cfg!(target_os = "macos") {
            keystroke.modifiers.platform && !keystroke.modifiers.control && !keystroke.modifiers.alt
        } else {
            keystroke.modifiers.control && !keystroke.modifiers.alt && !keystroke.modifiers.platform
        };
        if doc_edge_mod {
            let doc_edge = if cfg!(target_os = "macos") {
                match keystroke.key.as_str() {
                    "up" => Some(true),
                    "down" => Some(false),
                    _ => None,
                }
            } else {
                match keystroke.key.as_str() {
                    "home" => Some(true),
                    "end" => Some(false),
                    _ => None,
                }
            };
            if let Some(to_start) = doc_edge
                && self.navigate_document_edge(to_start, extend, window, cx)
            {
                return true;
            }
        }
        let word_mod = if cfg!(target_os = "macos") {
            keystroke.modifiers.alt && !keystroke.modifiers.control && !keystroke.modifiers.platform
        } else {
            keystroke.modifiers.control && !keystroke.modifiers.alt && !keystroke.modifiers.platform
        };
        if word_mod {
            match keystroke.key.as_str() {
                "left" | "right" => {
                    if self.navigate_word(keystroke.key == "left", extend, window, cx) {
                        return true;
                    }
                }
                "backspace" | "delete"
                    if !extend
                        && self.delete_word_at_boundary(
                            keystroke.key == "backspace",
                            window,
                            cx,
                        ) =>
                {
                    return true;
                }
                _ => {}
            }
        }
        false
    }

    /// Forwards keystrokes to the document's Neovim runtime when Neovim mode
    /// is enabled.
    pub(super) fn handle_nvim_key(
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
            || self.props_input.focus_handle(cx).is_focused(window)
            || matches!(
                self.props_edit,
                Some(super::ActivePropEdit::Checkbox { .. })
            )
        {
            return;
        }
        if !self.editor.read(cx).nvim_active() {
            return;
        }
        // In Normal mode inside an active inline table cell, handle h/j/k/l
        // directly (stopping propagation so keys never type into `self.input`
        // and never explode the table into raw Markdown via Neovim).
        if self.active_table.is_some()
            && self.editor.read(cx).nvim_state().mode == crate::shared::nvim::NvimMode::Normal
            && event.keystroke.modifiers == Modifiers::default()
            && matches!(event.keystroke.key.as_str(), "h" | "j" | "k" | "l")
        {
            window.prevent_default();
            cx.stop_propagation();
            let key = event.keystroke.key.as_str();
            let moved = match key {
                "j" => self.navigate(false, window, cx),
                "k" => self.navigate(true, window, cx),
                "h" => self.navigate_horizontal(true, window, cx),
                "l" => self.navigate_horizontal(false, window, cx),
                _ => false,
            };
            if !moved && matches!(key, "h" | "l") {
                let (val, cur) = {
                    let input = self.input.read(cx);
                    (input.value().to_string(), input.cursor())
                };
                let next_cur = if key == "h" {
                    val[..cur.min(val.len())]
                        .char_indices()
                        .next_back()
                        .map_or(0, |(b, _)| b)
                } else {
                    let c = cur.min(val.len());
                    val[c..]
                        .chars()
                        .next()
                        .map_or(val.len(), |ch| c + ch.len_utf8())
                };
                self.input.update(cx, |input, cx| {
                    input.set_selected_range(next_cur..next_cur, cx);
                });
            }
            if let Some(active) = self.active.clone() {
                let doc_cursor = active.start + self.input.read(cx).cursor().min(active.len());
                self.editor.update(cx, |ed, cx| {
                    ed.set_nvim_cursor_at_offset(doc_cursor, cx);
                });
                window.focus(&self.focus, cx);
            } else if self.active_table.is_some() {
                window.focus(&self.focus, cx);
            }
            return;
        }
        if self.doc_selection.take().is_some() {
            cx.notify();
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

    #[cfg(test)]
    pub(crate) fn folded_starts_is_empty(&self) -> bool {
        self.folded_starts.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn folded_count(&self) -> usize {
        self.folded_starts.len()
    }

    /// Resolves a Neovim display-line motion (`gj`, `gk`, `g0`, `g^`, `g$`, `gm`,
    /// `H`, `M`, `L`) against the rendered document's painted viewport and the
    /// active block's soft-wrapped layout.
    pub(super) fn resolve_nvim_display_motion(
        &self,
        req: &crate::shared::nvim::DisplayMotionRequest,
        anchor: &mut Option<crate::shared::nvim::display_motion::DisplayColAnchor>,
        cx: &App,
    ) -> Option<(usize, usize)> {
        use crate::shared::nvim::{DisplayMotion, byte_offset_to_nvim_pos};

        // Resolve viewport motions (`H`, `M`, `L`) against the full rendered
        // viewport (`unit_hits`) instead of the single active `Textarea`.
        if matches!(
            req.motion,
            DisplayMotion::ViewportTop
                | DisplayMotion::ViewportMiddle
                | DisplayMotion::ViewportBottom
        ) {
            *anchor = None;
            let hits = self.unit_hits.borrow();
            let visible: Vec<&super::UnitHitEntry> = hits
                .iter()
                .filter(|h| {
                    self.units
                        .iter()
                        .position(|u| u.range == h.range)
                        .is_none_or(|idx| !self.is_structured_frontmatter_unit(idx, cx))
                })
                .collect();
            if !visible.is_empty() {
                let n = visible.len();
                let count_off = req.count.saturating_sub(1);
                let pick = match req.motion {
                    DisplayMotion::ViewportTop => count_off.min(n - 1),
                    DisplayMotion::ViewportMiddle => n / 2,
                    DisplayMotion::ViewportBottom => (n - 1).saturating_sub(count_off),
                    _ => unreachable!(),
                };
                let range = &visible[pick].range;
                let slice = self.text.get(range.clone()).unwrap_or("");
                let first_nb = slice
                    .char_indices()
                    .find(|&(_, ch)| !ch.is_whitespace())
                    .map_or(0, |(rel, _)| rel);
                return Some(byte_offset_to_nvim_pos(&self.text, range.start + first_nb));
            }
        }

        let active = self.active.as_ref()?;
        if active.end > self.text.len() {
            return None;
        }
        let input = self.input.read(cx);

        // For single-step `gj` / `gk` at the top or bottom visual row of the
        // active block, derive `(visual_row, probe_x)` from `(req.line, req.col)`
        // (not `input.cursor_layout()`, which may be stale within the same tick)
        // and probe the adjacent painted unit in `unit_hits`.
        if req.count <= 1 && matches!(req.motion, DisplayMotion::Down | DisplayMotion::Up) {
            let up = matches!(req.motion, DisplayMotion::Up);
            let cur_doc =
                crate::shared::nvim::nvim_pos_to_byte_offset(&self.text, req.line, req.col);
            if cur_doc >= active.start && cur_doc <= active.end {
                let slice = input.value();
                let cur_local = boundary(slice.as_ref(), cur_doc - active.start);
                let dm = input.display_map();
                let visual_rows = dm.display_row_count().max(1);
                let cur_bounds = input.range_to_bounds(&(cur_local..cur_local));
                let visual_row = if visual_rows == 1 {
                    0
                } else {
                    let row_false = dm
                        .offset_to_display_row(cur_local, false)
                        .min(visual_rows - 1);
                    let row_true = dm
                        .offset_to_display_row(cur_local, true)
                        .min(visual_rows - 1);
                    cur_bounds
                        .zip(input.text_bounds())
                        .map(|(b, tb)| {
                            let lh = f32::from(b.size.height).max(1.0);
                            let rel_y = f32::from(b.origin.y - tb.top()).max(0.0);
                            ((rel_y / lh).round() as usize).min(visual_rows - 1)
                        })
                        .filter(|&r| r == row_false || r == row_true)
                        .unwrap_or(row_false)
                };
                let at_edge = if up {
                    visual_row == 0
                } else {
                    visual_row + 1 >= visual_rows
                };
                if at_edge {
                    let probe_x = match *anchor {
                        Some((al, ac, saved_x)) if al == req.line && ac == req.col => saved_x,
                        _ => cur_bounds
                            .map(|b| b.origin.x)
                            .or_else(|| input.text_bounds().map(|b| b.left()))?,
                    };
                    let next = if up {
                        self.units
                            .iter()
                            .rposition(|u| u.range.end < active.start)
                            .and_then(|idx| self.skip_folded_unit(idx, true))
                    } else {
                        self.units
                            .iter()
                            .position(|u| u.range.start > active.end)
                            .and_then(|idx| self.skip_folded_unit(idx, false))
                    };
                    if let Some(idx) = next
                        && !self.is_structured_frontmatter_unit(idx, cx)
                    {
                        let range = self.units[idx].range.clone();
                        let hit_bounds = self
                            .unit_hits
                            .borrow()
                            .iter()
                            .find(|h| !h.is_active && h.range == range)
                            .map(|h| h.bounds);
                        if let Some(bounds) = hit_bounds {
                            let probe_y = if up {
                                (bounds.bottom() - px(4.)).max(bounds.top())
                            } else {
                                (bounds.top() + px(4.)).min(bounds.bottom())
                            };
                            if let Some(mut off) = self
                                .hit_test_document_point(point(probe_x, probe_y), cx)
                                .filter(|&o| o >= range.start && o <= range.end)
                            {
                                // Clamp off the trailing EOL in Normal mode.
                                if !matches!(
                                    req.mode,
                                    crate::shared::nvim::NvimMode::Insert
                                        | crate::shared::nvim::NvimMode::Replace
                                ) && off >= range.end
                                    && range.end > range.start
                                {
                                    off = self.text[range.start..range.end]
                                        .char_indices()
                                        .next_back()
                                        .map_or(range.start, |(rel, _)| range.start + rel);
                                }
                                let (tl, tc) = byte_offset_to_nvim_pos(&self.text, off);
                                *anchor = Some((tl, tc, probe_x));
                                return Some((tl, tc));
                            }
                        }
                    }
                }
            }
        }

        let slice = input.value();
        crate::shared::nvim::display_motion::resolve_display_motion(
            input,
            &self.text,
            slice.as_ref(),
            active.start,
            req,
            anchor,
        )
    }

    pub(super) fn apply_nvim_editor_action(
        &mut self,
        action: crate::shared::nvim::NvimEditorAction,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::shared::nvim::NvimEditorAction;
        match action {
            NvimEditorAction::ScrollCenter
            | NvimEditorAction::ScrollTop
            | NvimEditorAction::ScrollBottom => {
                self.scroll_to_caret.set(true);
                cx.notify();
            }
            NvimEditorAction::ScrollDownLines(n) => {
                self.pending_scroll_fraction.set(None);
                self.list_state.scroll_by(px(n as f32 * 26.0));
                cx.notify();
            }
            NvimEditorAction::ScrollUpLines(n) => {
                self.pending_scroll_fraction.set(None);
                self.list_state.scroll_by(px(-(n as f32 * 26.0)));
                cx.notify();
            }
            NvimEditorAction::FoldOpenAll => {
                self.folded_starts.clear();
                self.bump_ui_revision();
                cx.notify();
            }
            NvimEditorAction::FoldCloseAll => {
                for unit in &self.units {
                    if matches!(unit.kind, LiveUnitKind::Heading { .. }) {
                        self.folded_starts.insert(unit.range.start);
                    }
                }
                self.bump_ui_revision();
                cx.notify();
            }
            NvimEditorAction::FoldToggle
            | NvimEditorAction::FoldOpen
            | NvimEditorAction::FoldClose => {
                let (line, col) = {
                    let st = self.editor.read(cx).nvim_state();
                    (st.line, st.col)
                };
                let cur_off = crate::shared::nvim::nvim_pos_to_byte_offset(&self.text, line, col);
                let heading_start = self
                    .units
                    .iter()
                    .rev()
                    .find(|u| {
                        matches!(u.kind, LiveUnitKind::Heading { .. }) && u.range.start <= cur_off
                    })
                    .map(|u| u.range.start);
                if let Some(start) = heading_start {
                    match action {
                        NvimEditorAction::FoldOpen => {
                            self.folded_starts.remove(&start);
                        }
                        NvimEditorAction::FoldClose => {
                            self.folded_starts.insert(start);
                        }
                        NvimEditorAction::FoldToggle if !self.folded_starts.remove(&start) => {
                            self.folded_starts.insert(start);
                        }
                        _ => {}
                    }
                    self.bump_ui_revision();
                    cx.notify();
                }
            }
        }
    }

    /// Synchronizes the active block, caret, focus, and Visual/block-cursor
    /// decorations with Neovim's latest state.
    pub(super) fn sync_nvim_state(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
        if !self.editor.read(cx).body_matches(&self.text, cx) && !self.input.read(cx).is_composing()
        {
            let current = self.editor.read(cx).body().read(cx).value().to_string();
            let prev_table_start = self.active_table.as_ref().map(|cell| {
                boundary(
                    &current,
                    map_offset(&self.text, &current, cell.table_range.start),
                )
            });
            self.doc_selection = None;
            self.pending_undo = None;
            if let Some((r_off, r_rem, r_ins)) = crate::shared::text::splice(&self.text, &current) {
                self.rebase_history_for_remote_splice(r_off, r_rem, r_ins.len());
            }
            self.set_text_local(current);
            self.last_source_text.clear();
            self.last_source_matches_text = true;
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
            if crate::shared::preview::embeds_attachment(&self.text) {
                self.refresh_attachments(window, cx);
            }
        }
        let mut doc_offset = crate::shared::nvim::nvim_pos_to_byte_offset(&self.text, line, col);
        let prev_line = self.last_nvim_line;
        self.last_nvim_line = Some(line);
        // Skip folded hidden sections when Neovim moves vertically into them.
        if !self.folded_starts.is_empty()
            && prev_line.is_some_and(|p| p != line)
            && let Some(unit_idx) = self
                .units
                .iter()
                .position(|u| doc_offset >= u.range.start && doc_offset <= u.range.end)
            && let Some((fold_hdr, fold_end)) = self.folded_range_containing(unit_idx)
        {
            let moving_down = prev_line.is_some_and(|p| line > p);
            let skip_idx = if moving_down && fold_end + 1 < self.units.len() {
                fold_end + 1
            } else {
                fold_hdr
            };
            let target_off = self.units[skip_idx].range.start;
            doc_offset = target_off;
            self.last_nvim_line =
                Some(crate::shared::nvim::byte_offset_to_nvim_pos(&self.text, target_off).0);
            self.editor.update(cx, |ed, cx| {
                ed.set_nvim_cursor_at_offset(target_off, cx);
            });
        }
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
        let is_insert = matches!(mode, crate::shared::nvim::NvimMode::Insert);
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
        self.active_table = None;
        self.table_menu = None;
        if range_changed || !is_insert {
            self.scroll_to_caret.set(true);
        }
        if !self.input.read(cx).is_composing() {
            let needs_value = self.input.read(cx).value().as_ref() != source.as_str();
            let needs_cursor =
                needs_value || !is_insert || self.input.read(cx).cursor() != local_caret;
            if needs_value || needs_cursor {
                if !needs_value {
                    self.clear_input_tokens(cx);
                }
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
}
