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
                    }
                    _ => {}
                }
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

    /// Resolves a Neovim display-line motion (`gj`, `gk`, `g0`, `g^`, `g$`, `gm`)
    /// against the currently active rendered block's soft-wrapped layout.
    pub(super) fn resolve_nvim_display_motion(
        &self,
        req: &crate::shared::nvim::DisplayMotionRequest,
        anchor: &mut Option<crate::shared::nvim::display_motion::DisplayColAnchor>,
        cx: &App,
    ) -> Option<(usize, usize)> {
        let active = self.active.as_ref()?;
        if active.end > self.text.len() {
            return None;
        }
        let input = self.input.read(cx);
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
        let doc_offset = crate::shared::nvim::nvim_pos_to_byte_offset(&self.text, line, col);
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
