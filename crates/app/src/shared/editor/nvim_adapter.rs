//! Embedded Neovim (WASI) modal editing integration for [`DocumentEditor`].

use std::rc::Rc;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::input::{TextDecoration, TextDecorationCollection};
use gpui_kit::*;

use super::{DisplayMotionResolver, DocumentEditor, EditorEvent, position};
use crate::shared::backend::Backend;

/// Encapsulated embedded Neovim modal-editing state owned by [`DocumentEditor`].
#[derive(Default)]
pub(super) struct NvimEditorState {
    pub runtime: Option<Rc<dyn crate::shared::nvim::NvimRuntime>>,
    pub ready: bool,
    pub relative_line_numbers: bool,
    pub state: crate::shared::nvim::NvimState,
    pub marks: Option<TextDecorationCollection>,
    pub was_focused: bool,
    /// `(text, byte_cursor)` snapshot taken when entering Insert/Replace mode
    /// so committed edits can be replayed via `nvim_input` (preserving `.`,
    /// `Ctrl-v I`, `10i-`, `cgn`, and Japanese IME commits).
    pub insert_base: Option<(String, usize)>,
    /// True while `<Esc>` is replaying an Insert-mode delta into Neovim;
    /// intermediate `BufferTextChanged` echoes are buffered until Normal mode
    /// arrives so GPUI never flashes partial text or triggers CRDT churn.
    pub flushing_insert: bool,
    pub pending_flush_text: Option<String>,
    /// Number of upcoming keystrokes in Insert mode that must be forwarded
    /// straight to Neovim instead of typed into GPUI (e.g. register name after
    /// `<C-r>`, or 2 digraph characters after `<C-k>`).
    pub insert_pending_keys: u8,
    pub last_clipboard: Option<String>,
    /// Focus handles of an attached rendered editor view (`outer`, `input`) so
    /// Neovim stays active and polls while the tab is in Rendered mode.
    pub external_focus: Option<(FocusHandle, FocusHandle)>,
    /// Display-line motion resolver for an attached rendered editor view.
    pub external_display_motion: Option<DisplayMotionResolver>,
    /// Persistent pixel-X anchor across consecutive `gj` / `gk` / `g$` motions.
    pub display_col_anchor: Option<crate::shared::nvim::display_motion::DisplayColAnchor>,
    pub _poll: Option<Task<()>>,
}

impl<B: Backend> DocumentEditor<B> {
    /// Attaches or detaches the shared Neovim WASI runtime for this editor.
    pub fn set_nvim(
        &mut self,
        runtime: Option<Rc<dyn crate::shared::nvim::NvimRuntime>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.nvim.runtime = runtime;
        self.nvim.ready = self.nvim.runtime.as_ref().is_some_and(|rt| rt.is_ready());
        self.nvim.state = crate::shared::nvim::NvimState::default();
        self.nvim.was_focused = false;
        self.nvim.insert_base = None;
        self.nvim.flushing_insert = false;
        self.nvim.pending_flush_text = None;
        self.nvim.insert_pending_keys = 0;
        self.nvim.last_clipboard = None;
        self.nvim.display_col_anchor = None;
        self.nvim._poll = None;
        if let Some(rt) = &self.nvim.runtime {
            if self.nvim.ready && !self.pending {
                let text = self.body.read(cx).value().to_string();
                let pos = crate::shared::nvim::byte_offset_to_nvim_pos(
                    &text,
                    self.body.read(cx).cursor(),
                );
                rt.switch_document(&self.resource.encode(), &text, Some(pos));
            }
            let mut wake = rt.subscribe_wake();
            self.nvim._poll = Some(cx.spawn_in(window, async move |this, cx| {
                use futures::StreamExt as _;
                while wake.next().await.is_some() {
                    let keep = this
                        .update_in(cx, |this, window, cx| {
                            if this.nvim.runtime.is_none() {
                                return false;
                            }
                            this.poll_nvim(window, cx);
                            true
                        })
                        .unwrap_or(false);
                    if !keep {
                        break;
                    }
                }
            }));
        }
        self.update_nvim_marks(cx);
        cx.emit(EditorEvent::NvimStateChanged);
        cx.notify();
    }

    /// Registers the focus handles of an attached rendered editor so Neovim
    /// polls and stays synced while the tab is in Rendered mode.
    pub fn set_nvim_external_focus(&mut self, focus: Option<(FocusHandle, FocusHandle)>) {
        self.nvim.external_focus = focus;
    }

    /// Registers a display-line motion resolver for an attached rendered editor
    /// so `gj`, `gk`, `g0`, `g^`, `g$`, and `gm` follow rendered visual wraps.
    pub fn set_nvim_external_display_motion(&mut self, resolver: Option<DisplayMotionResolver>) {
        self.nvim.external_display_motion = resolver;
    }

    /// Updates Neovim's UI viewport `(cols, rows)` and enables host-resolved
    /// display-line motions when the editor is laid out.
    pub fn set_nvim_viewport(&self, cols: u64, rows: u64) {
        if let Some(rt) = &self.nvim.runtime
            && self.nvim.ready
        {
            rt.set_viewport(cols, rows, true);
        }
    }

    pub(super) fn sync_nvim_viewport(&self, window: &Window, cx: &App) {
        let Some(rt) = &self.nvim.runtime else {
            return;
        };
        if !self.nvim.ready {
            return;
        }
        let body = self.body.read(cx);
        let (cols, rows) = if let Some(row_bounds) = body
            .row_bounds(self.nvim.state.line)
            .or_else(|| body.row_bounds(0))
        {
            let gutter = body.text_origin_offset().unwrap_or(px(0.));
            let text_w = (row_bounds.size.width - gutter).max(px(120.));
            let line_h = body
                .range_to_bounds(&(0..0))
                .map_or(px(22.), |b| b.size.height);
            crate::shared::nvim::display_motion::estimate_viewport_cells(
                text_w,
                window.viewport_size().height,
                line_h,
            )
        } else {
            (120, 40)
        };
        rt.set_viewport(cols, rows, true);
    }

    pub fn nvim_active(&self) -> bool {
        self.nvim.runtime.is_some()
    }

    pub fn nvim_ready(&self) -> bool {
        self.nvim.runtime.is_some() && self.nvim.ready
    }

    pub fn nvim_state(&self) -> &crate::shared::nvim::NvimState {
        &self.nvim.state
    }

    pub fn nvim_is_insert(&self) -> bool {
        self.nvim.runtime.is_some()
            && self.nvim.ready
            && matches!(self.nvim.state.mode, crate::shared::nvim::NvimMode::Insert)
    }

    /// Updates the hidden source editor's caret byte offset to match edits
    /// performed in Rendered mode before flushing Insert mode back to Neovim,
    /// without stealing window focus from the active rendered input.
    pub fn sync_body_cursor_offset(
        &mut self,
        offset: usize,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let clamped = {
            let text = self.body.read(cx).value();
            text.floor_char_boundary(offset.min(text.len()))
        };
        self.body.update(cx, |body, cx| {
            body.set_selected_range(clamped..clamped, cx);
        });
    }

    /// Moves Neovim's cursor to the document byte `offset` (e.g. after clicking
    /// a block in Rendered mode).
    pub fn set_nvim_cursor_at_offset(&mut self, offset: usize, cx: &App) {
        if let Some(rt) = &self.nvim.runtime
            && self.nvim.ready
        {
            let text = self.body.read(cx).value().to_string();
            let (line, col) =
                crate::shared::nvim::byte_offset_to_nvim_pos(&text, offset.min(text.len()));
            rt.set_cursor(line, col);
        }
    }

    /// Forwards a key event from Rendered mode to this document's Neovim
    /// instance, respecting the rendered editor's IME composition state.
    pub fn forward_nvim_key(
        &mut self,
        event: &KeyDownEvent,
        composing: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if composing {
            return;
        }
        self.handle_nvim_key(event, window, cx);
    }

    /// Current Neovim readiness, mode, live cursor `(line, col)`, and pending
    /// `showcmd` text for the workbench status bar.
    pub fn nvim_status(
        &self,
        cx: &App,
    ) -> Option<(bool, crate::shared::nvim::NvimMode, usize, usize, &str)> {
        self.nvim.runtime.as_ref()?;
        if !self.nvim.ready {
            return Some((false, self.nvim.state.mode, 0, 0, ""));
        }
        let (line, col) = if matches!(self.nvim.state.mode, crate::shared::nvim::NvimMode::Insert) {
            let body = self.body.read(cx);
            crate::shared::nvim::byte_offset_to_nvim_pos(body.value().as_ref(), body.cursor())
        } else {
            (self.nvim.state.line, self.nvim.state.col)
        };
        Some((
            true,
            self.nvim.state.mode,
            line,
            col,
            self.nvim.state.showcmd.as_str(),
        ))
    }

    /// Syncs the host system clipboard into Neovim synchronously when available
    /// (desktop). If `paste_keys` is provided and the clipboard changed, passes
    /// them to `_G.__refmd_set_clipboard` so `setreg` completes before `p`/`P`.
    /// Returns `(sync_available, keys_already_sent)`.
    fn sync_host_clipboard_to_nvim(&mut self, paste_keys: Option<&str>, cx: &App) -> (bool, bool) {
        let Some(rt) = &self.nvim.runtime else {
            return (false, false);
        };
        if !self.nvim.ready {
            return (false, false);
        }
        if let Some(item) = cx.read_from_clipboard() {
            if let Some(text) = item.text()
                && self.nvim.last_clipboard.as_deref() != Some(text.as_str())
            {
                rt.set_clipboard(&text, paste_keys);
                self.nvim.last_clipboard = Some(text);
                return (true, paste_keys.is_some());
            }
            return (true, false);
        }
        (false, false)
    }

    fn flush_insert_to_nvim(
        &mut self,
        rt: &dyn crate::shared::nvim::NvimRuntime,
        suffix_keys: &str,
        cx: &App,
    ) {
        let (current, current_cursor) = {
            let body = self.body.read(cx);
            (body.value().to_string(), body.cursor())
        };
        if let Some((base, cursor)) = self.nvim.insert_base.take() {
            if current == base {
                if current_cursor != cursor {
                    let (line, col) =
                        crate::shared::nvim::byte_offset_to_nvim_pos(&current, current_cursor);
                    if suffix_keys == "<Esc>" {
                        rt.send_input(suffix_keys);
                        let normal_col = if col > 0 {
                            let line_start = current_cursor - col;
                            current[line_start..current_cursor]
                                .char_indices()
                                .next_back()
                                .map_or(0, |(idx, _)| idx)
                        } else {
                            0
                        };
                        rt.set_cursor(line, normal_col);
                        return;
                    }
                    rt.set_cursor(line, col);
                }
                rt.send_input(suffix_keys);
                return;
            }
            if let Some(delta_keys) =
                crate::shared::nvim::protocol::insert_delta_to_nvim_input(&base, cursor, &current)
                && !delta_keys.contains("<CR>")
            {
                if suffix_keys == "<Esc>" {
                    self.nvim.flushing_insert = true;
                    self.nvim.pending_flush_text = None;
                }
                rt.send_input(&format!("{delta_keys}{suffix_keys}"));
                return;
            }
        }
        let (line, col) = crate::shared::nvim::byte_offset_to_nvim_pos(&current, current_cursor);
        if suffix_keys != "<Esc>" {
            let line_text = current.split('\n').nth(line).unwrap_or("");
            let row = line + 1;
            let reanchor = if line_text.is_empty() {
                format!("<Esc>{row}Gi{suffix_keys}")
            } else if col >= line_text.len() {
                format!("<Esc>{row}G$a{suffix_keys}")
            } else {
                let char_col = line_text[..col].chars().count() + 1;
                format!("<Esc>{row}G{char_col}|i{suffix_keys}")
            };
            rt.sync_text_and_input(&current, Some((line, col)), &reanchor);
        } else {
            rt.sync_text_and_input(&current, Some((line, col)), suffix_keys);
        }
    }

    pub(super) fn nvim_is_non_insert(&self) -> bool {
        self.nvim.runtime.is_some()
            && self.nvim.ready
            && !matches!(self.nvim.state.mode, crate::shared::nvim::NvimMode::Insert)
    }

    pub(super) fn update_nvim_marks(&mut self, cx: &mut Context<Self>) {
        let mut decorations = Vec::new();
        if self.nvim.runtime.is_some() && self.nvim.ready {
            let text = self.body.read(cx).value().to_string();
            let mode = self.nvim.state.mode;
            let primary = cx.theme().primary;
            let warning = cx.theme().warning;
            if !self.nvim.state.search_matches.is_empty() {
                let cursor_off = crate::shared::nvim::nvim_pos_to_byte_offset(
                    &text,
                    self.nvim.state.line,
                    self.nvim.state.col,
                );
                for range in crate::shared::nvim::search_match_byte_ranges(
                    &text,
                    &self.nvim.state.search_matches,
                ) {
                    let active = cursor_off >= range.start && cursor_off < range.end;
                    decorations.push(TextDecoration::new(
                        range,
                        gpui_kit::HighlightStyle {
                            background_color: Some(warning.opacity(if active {
                                0.52
                            } else {
                                0.28
                            })),
                            ..Default::default()
                        },
                    ));
                }
            }
            if let Some(sel) = self.nvim.state.selection {
                for range in crate::shared::nvim::visual_byte_ranges(&text, mode, sel) {
                    decorations.push(TextDecoration::new(
                        range,
                        gpui_kit::HighlightStyle {
                            background_color: Some(primary.opacity(0.24)),
                            ..Default::default()
                        },
                    ));
                }
            }
            if !matches!(mode, crate::shared::nvim::NvimMode::Insert)
                && let Some(range) = crate::shared::nvim::block_cursor_byte_range(
                    &text,
                    self.nvim.state.line,
                    self.nvim.state.col,
                )
            {
                decorations.push(TextDecoration::new(
                    range,
                    crate::shared::nvim::cursor_highlight(mode, cx),
                ));
            }
        }
        let layer = self.nvim.marks.take();
        if !decorations.is_empty() || layer.is_some() {
            self.nvim.marks = Some(self.set_layer(layer, decorations, cx));
        }
    }

    pub(super) fn sync_nvim_buffer(&self, cx: &App) {
        if let Some(rt) = &self.nvim.runtime
            && self.nvim.ready
            && !self.pending
        {
            let text = self.body.read(cx).value().to_string();
            let pos =
                crate::shared::nvim::byte_offset_to_nvim_pos(&text, self.body.read(cx).cursor());
            rt.switch_document(&self.resource.encode(), &text, Some(pos));
        }
    }

    fn apply_nvim_editor_action(
        &mut self,
        action: crate::shared::nvim::NvimEditorAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::shared::nvim::NvimEditorAction;
        let line = self.nvim.state.line;
        let col = self.nvim.state.col;
        match action {
            NvimEditorAction::ScrollDownLines(n) => {
                self.body.update(cx, |body, cx| {
                    let lh = f64::from(f32::from(body.line_height().unwrap_or(px(22.))));
                    body.scroll_by_y_f64(-(n as f64) * lh, cx);
                });
            }
            NvimEditorAction::ScrollUpLines(n) => {
                self.body.update(cx, |body, cx| {
                    let lh = f64::from(f32::from(body.line_height().unwrap_or(px(22.))));
                    body.scroll_by_y_f64((n as f64) * lh, cx);
                });
            }
            NvimEditorAction::ScrollCenter
            | NvimEditorAction::ScrollTop
            | NvimEditorAction::ScrollBottom => {
                let text = self.body.read(cx).value().to_string();
                let off = crate::shared::nvim::nvim_pos_to_byte_offset(&text, line, col);
                let vp_h = f64::from(f32::from(window.viewport_size().height));
                self.body.update(cx, |body, cx| {
                    if let Some(b) = body.range_to_bounds(&(off..off)) {
                        let cur_y = f64::from(f32::from(b.origin.y));
                        let cur_h = f64::from(f32::from(b.size.height));
                        let target_y = match action {
                            NvimEditorAction::ScrollCenter => vp_h * 0.5 - cur_h * 0.5,
                            NvimEditorAction::ScrollTop => 100.0,
                            NvimEditorAction::ScrollBottom => (vp_h - 100.0 - cur_h).max(100.0),
                            _ => cur_y,
                        };
                        let delta = target_y - cur_y;
                        if delta.abs() > 1.0 {
                            body.scroll_by_y_f64(delta, cx);
                        }
                    }
                });
            }
            NvimEditorAction::FoldOpenAll => {
                self.body.update(cx, |body, cx| body.unfold_all(cx));
            }
            NvimEditorAction::FoldCloseAll => {
                self.body.update(cx, |body, cx| body.fold_all(cx));
            }
            NvimEditorAction::FoldToggle
            | NvimEditorAction::FoldOpen
            | NvimEditorAction::FoldClose => {
                self.body.update(cx, |body, cx| {
                    let start = body
                        .fold_candidates()
                        .iter()
                        .rev()
                        .find(|cand| cand.start_line <= line && line <= cand.end_line)
                        .map(|cand| cand.start_line);
                    if let Some(start_line) = start {
                        match action {
                            NvimEditorAction::FoldOpen => {
                                body.set_folded(start_line, false, cx);
                            }
                            NvimEditorAction::FoldClose => {
                                body.set_folded(start_line, true, cx);
                            }
                            NvimEditorAction::FoldToggle
                                if !body.set_folded(start_line, true, cx) =>
                            {
                                body.set_folded(start_line, false, cx);
                            }
                            _ => {}
                        }
                    }
                });
            }
        }
    }

    pub(super) fn poll_nvim(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(rt) = self.nvim.runtime.clone() else {
            return;
        };
        let external_focused = self
            .nvim
            .external_focus
            .as_ref()
            .is_some_and(|(outer, input)| outer.is_focused(window) || input.is_focused(window));
        let source_focused =
            self.body.focus_handle(cx).is_focused(window) || self.focus.is_focused(window);
        let focused = source_focused || external_focused;
        let mut changed = false;

        if !self.nvim.ready && rt.is_ready() {
            self.nvim.ready = true;
            if focused {
                self.sync_nvim_buffer(cx);
                self.sync_nvim_viewport(window, cx);
                self.nvim.was_focused = true;
                if source_focused
                    && self.nvim_is_non_insert()
                    && self.body.focus_handle(cx).is_focused(window)
                {
                    window.focus(&self.focus, cx);
                }
            }
            changed = true;
        } else if self.nvim.ready && !focused {
            self.nvim.was_focused = false;
            return;
        } else if self.nvim.ready && focused && !self.nvim.was_focused {
            self.nvim.was_focused = true;
            self.sync_nvim_buffer(cx);
            self.sync_nvim_viewport(window, cx);
            if source_focused
                && self.nvim_is_non_insert()
                && self.body.focus_handle(cx).is_focused(window)
            {
                window.focus(&self.focus, cx);
            }
        }

        let events = rt.drain_events();
        for event in events {
            match event {
                crate::shared::nvim::NvimEvent::Ready => {
                    self.nvim.ready = true;
                    if focused {
                        self.sync_nvim_buffer(cx);
                        self.sync_nvim_viewport(window, cx);
                        self.nvim.was_focused = true;
                        if source_focused
                            && self.nvim_is_non_insert()
                            && self.body.focus_handle(cx).is_focused(window)
                        {
                            window.focus(&self.focus, cx);
                        }
                    }
                    changed = true;
                }
                crate::shared::nvim::NvimEvent::BufferTextChanged(new_text) => {
                    if self.nvim.flushing_insert {
                        self.nvim.pending_flush_text = Some(new_text);
                    } else if self.editable
                        && self.body.read(cx).value().as_ref() != new_text.as_str()
                    {
                        let offset = crate::shared::nvim::nvim_pos_to_byte_offset(
                            &new_text,
                            self.nvim.state.line,
                            self.nvim.state.col,
                        );
                        let pos = position(&new_text, offset);
                        self.body.update(cx, |body, cx| {
                            body.set_value(new_text.clone(), window, cx);
                            body.set_cursor_position(pos, window, cx);
                        });
                        // Clear `nvim_insert_base` so the accompanying `StateChanged`
                        // applies Neovim's updated cursor and re-snapshots the base.
                        self.nvim.insert_base = None;
                        self.nvim.display_col_anchor = None;
                        self.schedule_save(cx);
                        changed = true;
                    }
                }
                crate::shared::nvim::NvimEvent::StateChanged(state) => {
                    let prev_mode = self.nvim.state.mode;
                    let (line, col) = (state.line, state.col);
                    self.nvim.state = state;
                    let was_insert = matches!(prev_mode, crate::shared::nvim::NvimMode::Insert);
                    let is_insert =
                        matches!(self.nvim.state.mode, crate::shared::nvim::NvimMode::Insert);
                    if !is_insert {
                        self.nvim.insert_pending_keys = 0;
                    }
                    if !is_insert && self.nvim.flushing_insert {
                        self.nvim.flushing_insert = false;
                        if let Some(final_text) = self.nvim.pending_flush_text.take()
                            && self.editable
                            && self.body.read(cx).value().as_ref() != final_text.as_str()
                        {
                            self.body.update(cx, |body, cx| {
                                body.set_value(final_text, window, cx);
                            });
                            self.schedule_save(cx);
                        }
                    }
                    if !is_insert || !was_insert || self.nvim.insert_base.is_none() {
                        let text = self.body.read(cx).value().to_string();
                        let offset = crate::shared::nvim::nvim_pos_to_byte_offset(&text, line, col);
                        let pos = position(&text, offset);
                        self.body.update(cx, |body, cx| {
                            body.set_cursor_position(pos, window, cx);
                        });
                        if is_insert {
                            self.nvim.insert_base = Some((text, offset));
                        } else {
                            self.nvim.insert_base = None;
                        }
                    }
                    changed = true;
                }
                crate::shared::nvim::NvimEvent::WorkbenchAction(action) => {
                    if matches!(
                        action,
                        crate::shared::nvim::NvimWorkbenchAction::Save
                            | crate::shared::nvim::NvimWorkbenchAction::SaveAndClose
                    ) {
                        self.save_now(cx);
                    }
                    cx.emit(EditorEvent::NvimAction(action));
                }
                crate::shared::nvim::NvimEvent::EditorAction(action) => {
                    if external_focused {
                        cx.emit(EditorEvent::NvimEditorAction(action));
                    } else {
                        self.apply_nvim_editor_action(action, window, cx);
                    }
                }
                crate::shared::nvim::NvimEvent::ClipboardWrite(text) => {
                    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text.clone()));
                    self.nvim.last_clipboard = Some(text);
                }
                crate::shared::nvim::NvimEvent::DisplayMotionRequest(req) => {
                    let target = if external_focused {
                        self.nvim
                            .external_display_motion
                            .as_ref()
                            .and_then(|resolve| {
                                resolve(&req, &mut self.nvim.display_col_anchor, cx)
                            })
                    } else {
                        let body = self.body.read(cx);
                        let text = body.value();
                        crate::shared::nvim::display_motion::resolve_display_motion(
                            body,
                            text.as_ref(),
                            text.as_ref(),
                            0,
                            &req,
                            &mut self.nvim.display_col_anchor,
                        )
                    };
                    rt.respond_display_motion(req.msgid, target);
                }
                crate::shared::nvim::NvimEvent::Error(msg) => {
                    cx.emit(EditorEvent::Failed(msg.into()));
                }
            }
        }
        if changed {
            // Reconcile focus AFTER any `body.set_value` / `set_cursor_position`
            // calls (which focus `body` internally).
            if self.nvim.ready && source_focused {
                let is_insert =
                    matches!(self.nvim.state.mode, crate::shared::nvim::NvimMode::Insert);
                if is_insert && !self.body.focus_handle(cx).is_focused(window) {
                    self.body.update(cx, |body, cx| body.focus(window, cx));
                } else if !is_insert && self.body.focus_handle(cx).is_focused(window) {
                    window.focus(&self.focus, cx);
                }
            } else if self.nvim.ready
                && external_focused
                && let Some((outer, input)) = self.nvim.external_focus.clone()
            {
                let is_insert =
                    matches!(self.nvim.state.mode, crate::shared::nvim::NvimMode::Insert);
                if is_insert && !input.is_focused(window) {
                    window.focus(&input, cx);
                } else if !is_insert && !outer.is_focused(window) {
                    window.focus(&outer, cx);
                }
            }
            self.update_nvim_marks(cx);
            cx.emit(EditorEvent::NvimStateChanged);
            cx.notify();
        }
    }

    pub(super) fn handle_nvim_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.title.focus_handle(cx).is_focused(window) {
            return;
        }
        let Some(rt) = self.nvim.runtime.clone() else {
            return;
        };
        if !self.nvim.ready {
            if rt.is_ready() {
                self.nvim.ready = true;
                self.sync_nvim_buffer(cx);
            } else {
                return;
            }
        }
        if self.body.read(cx).is_composing() {
            return;
        }
        let ks = &event.keystroke;
        let is_insert = matches!(self.nvim.state.mode, crate::shared::nvim::NvimMode::Insert);
        if is_insert {
            let is_escape =
                ks.key == "escape" || (ks.modifiers.control && (ks.key == "[" || ks.key == "c"));
            if is_escape {
                self.poll_nvim(window, cx);
                self.nvim.state.message = None;
                self.nvim.insert_pending_keys = 0;
                self.flush_insert_to_nvim(rt.as_ref(), "<Esc>", cx);
                window.prevent_default();
                cx.stop_propagation();
                return;
            }
            if self.nvim.insert_pending_keys > 0 {
                if let Some(keys) = crate::shared::nvim::protocol::keystroke_to_nvim(
                    &ks.key,
                    ks.key_char.as_deref(),
                    ks.modifiers.control,
                    ks.modifiers.alt,
                    ks.modifiers.platform,
                    ks.modifiers.shift,
                ) {
                    if keys == "=" {
                        // `<C-r>=` enters Neovim's expression command-line mode;
                        // switch optimistically so fast typing goes to Neovim
                        // before its async ModeChanged arrives.
                        self.nvim.insert_pending_keys = 0;
                        self.nvim.state.mode = crate::shared::nvim::NvimMode::Command;
                    } else {
                        self.nvim.insert_pending_keys =
                            self.nvim.insert_pending_keys.saturating_sub(1);
                    }
                    self.nvim.insert_base = None;
                    rt.send_input(&keys);
                    window.prevent_default();
                    cx.stop_propagation();
                    self.poll_nvim(window, cx);
                }
                return;
            }
            let is_insert_ctrl = ks.modifiers.control
                && !ks.modifiers.alt
                && !ks.modifiers.platform
                && matches!(
                    ks.key.as_str(),
                    "w" | "u" | "r" | "o" | "t" | "d" | "n" | "p" | "h" | "a" | "e" | "y" | "k"
                );
            if is_insert_ctrl {
                self.poll_nvim(window, cx);
                if ks.key == "r" {
                    let _ = self.sync_host_clipboard_to_nvim(None, cx);
                    self.nvim.insert_pending_keys = 1;
                } else if ks.key == "k" {
                    self.nvim.insert_pending_keys = 2;
                }
                let ctrl_key = format!("<C-{}>", ks.key);
                self.flush_insert_to_nvim(rt.as_ref(), &ctrl_key, cx);
                if ks.key == "o" {
                    // `<C-o>` runs one Normal-mode command (`niI`); switch
                    // optimistically so immediately following keys (e.g. `<C-o>dw`)
                    // route to Neovim instead of leaking into GPUI.
                    self.nvim.state.mode = crate::shared::nvim::NvimMode::Normal;
                    self.nvim.insert_base = None;
                }
                window.prevent_default();
                cx.stop_propagation();
                return;
            }
            return;
        }
        let in_command = matches!(self.nvim.state.mode, crate::shared::nvim::NvimMode::Command);
        let is_plain_paste = !in_command
            && !ks.modifiers.control
            && !ks.modifiers.alt
            && !ks.modifiers.platform
            && matches!(ks.key.as_str(), "p" | "P");
        let is_register_prefix = !in_command && ks.key_char.as_deref() == Some("\"");
        if is_register_prefix || is_plain_paste {
            let paste_keys = is_plain_paste
                .then(|| {
                    crate::shared::nvim::protocol::keystroke_to_nvim(
                        &ks.key,
                        ks.key_char.as_deref(),
                        ks.modifiers.control,
                        ks.modifiers.alt,
                        ks.modifiers.platform,
                        ks.modifiers.shift,
                    )
                })
                .flatten();
            let (synced_sync, keys_sent) =
                self.sync_host_clipboard_to_nvim(paste_keys.as_deref(), cx);
            if keys_sent {
                if !in_command {
                    self.nvim.state.message = None;
                }
                window.prevent_default();
                cx.stop_propagation();
                self.poll_nvim(window, cx);
                return;
            }
            if !synced_sync {
                // On Web, `read_from_clipboard` is always `None`; start an async
                // read synchronously inside the keydown event to keep browser
                // user activation.
                let read = cx.read_from_clipboard_async();
                if let Some(keys) = paste_keys {
                    if !in_command {
                        self.nvim.state.message = None;
                    }
                    window.prevent_default();
                    cx.stop_propagation();
                    cx.spawn_in(window, async move |this, cx| {
                        let clip_text = read.await.ok().flatten().and_then(|item| item.text());
                        let _ = this.update_in(cx, |this, window, cx| {
                            if let Some(text) = clip_text
                                && this.nvim.last_clipboard.as_deref() != Some(text.as_str())
                            {
                                rt.set_clipboard(&text, Some(&keys));
                                this.nvim.last_clipboard = Some(text);
                            } else {
                                rt.send_input(&keys);
                            }
                            this.poll_nvim(window, cx);
                        });
                    })
                    .detach();
                    return;
                } else {
                    let rt_bg = rt.clone();
                    cx.spawn(async move |this, cx| {
                        if let Ok(Some(item)) = read.await
                            && let Some(text) = item.text()
                        {
                            let _ = this.update(cx, |this, _| {
                                if this.nvim.last_clipboard.as_deref() != Some(text.as_str()) {
                                    rt_bg.set_clipboard(&text, None);
                                    this.nvim.last_clipboard = Some(text);
                                }
                            });
                        }
                    })
                    .detach();
                }
            }
        }
        if let Some(keys) = crate::shared::nvim::protocol::keystroke_to_nvim(
            &ks.key,
            ks.key_char.as_deref(),
            ks.modifiers.control,
            ks.modifiers.alt,
            ks.modifiers.platform,
            ks.modifiers.shift,
        ) {
            if !matches!(self.nvim.state.mode, crate::shared::nvim::NvimMode::Command) {
                self.nvim.state.message = None;
            }
            rt.send_input(&keys);
            window.prevent_default();
            cx.stop_propagation();
            self.poll_nvim(window, cx);
        }
    }

    /// Overlay shown on empty lines in Neovim Normal / Visual / Command modes:
    /// paints Visual selection highlights on selected empty lines (where
    /// `TextDecoration` has no characters to color) and the block cursor when
    /// the caret sits on an empty line.
    pub(super) fn render_empty_line_nvim_cursor(&self, cx: &App) -> Option<AnyElement> {
        self.nvim.runtime.as_ref()?;
        if !self.nvim.ready || matches!(self.nvim.state.mode, crate::shared::nvim::NvimMode::Insert)
        {
            return None;
        }
        let body = self.body.clone();
        let text = body.read(cx).value();
        let mode = self.nvim.state.mode;
        let is_visual_line = matches!(mode, crate::shared::nvim::NvimMode::VisualLine);

        // Empty lines covered by a Visual selection need an explicit quad
        // because there are zero characters for `TextDecoration` to highlight.
        let mut visual_empty_offsets: Vec<usize> = Vec::new();
        if let Some(sel) = self.nvim.state.selection {
            let min_line = sel.anchor_line.min(sel.head_line);
            let max_line = sel.anchor_line.max(sel.head_line);
            let mut offset = 0usize;
            for (line_idx, raw) in text.split('\n').enumerate() {
                if line_idx > max_line {
                    break;
                }
                if line_idx >= min_line && raw.trim_end_matches('\r').is_empty() {
                    visual_empty_offsets.push(offset);
                }
                offset += raw.len() + 1;
            }
        }

        let cursor_offset = crate::shared::nvim::block_cursor_byte_range(
            text.as_ref(),
            self.nvim.state.line,
            self.nvim.state.col,
        )
        .is_none()
        .then(|| {
            crate::shared::nvim::nvim_pos_to_byte_offset(
                text.as_ref(),
                self.nvim.state.line,
                self.nvim.state.col,
            )
        });

        if visual_empty_offsets.is_empty() && cursor_offset.is_none() {
            return None;
        }

        let color = cx.theme().primary;
        let visual_color = color.opacity(0.24);
        let is_replace = matches!(mode, crate::shared::nvim::NvimMode::Replace);
        Some(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, cx| {
                    let body_ref = body.read(cx);
                    window.with_content_mask(Some(ContentMask { bounds }), |window| {
                        for &off in &visual_empty_offsets {
                            if let Some(at) = body_ref.range_to_bounds(&(off..off))
                                && at.bottom() >= bounds.top()
                                && at.top() <= bounds.bottom()
                            {
                                let width = if is_visual_line {
                                    (bounds.right() - at.origin.x).max(px(8.))
                                } else {
                                    px(8.)
                                };
                                let rect = Bounds::new(
                                    at.origin,
                                    size(width, at.size.height.max(px(14.))),
                                );
                                window.paint_quad(fill(rect, visual_color));
                            }
                        }
                        if let Some(off) = cursor_offset
                            && let Some(at) = body_ref.range_to_bounds(&(off..off))
                            && at.bottom() >= bounds.top()
                            && at.top() <= bounds.bottom()
                        {
                            let cursor_bounds = if is_replace {
                                Bounds::new(
                                    point(at.origin.x, at.bottom() - px(2.)),
                                    size(px(8.), px(2.)),
                                )
                            } else {
                                Bounds::new(at.origin, size(px(8.), at.size.height.max(px(14.))))
                            };
                            window.paint_quad(fill(cursor_bounds, color).corner_radii(px(1.)));
                        }
                    });
                },
            )
            .absolute()
            .inset_0()
            .into_any_element(),
        )
    }

    /// Floating command-line pill shown only while typing `:`, `/`, or `?` in
    /// Neovim mode (or briefly for an Ex message). Mode and cursor live in the
    /// workbench's existing status bar.
    pub(crate) fn render_nvim_cmdline(&self, cx: &App) -> Option<AnyElement> {
        self.nvim.runtime.as_ref()?;
        if !self.nvim.ready {
            return None;
        }
        let text = if self.nvim.state.cmdline.visible {
            format!(
                "{}{}",
                self.nvim.state.cmdline.prompt, self.nvim.state.cmdline.content
            )
        } else if let Some(msg) = &self.nvim.state.message
            && !msg.is_empty()
        {
            msg.clone()
        } else {
            return None;
        };
        Some(
            div()
                .id("nvim-cmdline")
                .absolute()
                .bottom_3()
                .left_1_2()
                .px_3()
                .py_1()
                .max_w(rems(32.))
                .rounded(cx.theme().radius)
                .border_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().popover)
                .text_color(cx.theme().popover_foreground)
                .text_xs()
                .shadow_sm()
                .truncate()
                .child(text)
                .into_any_element(),
        )
    }
}
