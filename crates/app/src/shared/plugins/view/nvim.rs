//! Embedded Neovim (WASI) modal editing integration for [`PluginView`]
//! `<textarea>` controls (such as the Journal composer/entry editor and Canvas
//! card editors).

use std::rc::Rc;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::input::{Position, TextDecoration, TextareaState};
use gpui_kit::*;

use super::{FieldState, PluginView};
use crate::shared::text::line_and_column;

/// Neovim modal-editing state owned by [`PluginView`].
pub(super) struct PluginNvimState {
    pub runtime: Option<Rc<dyn crate::shared::nvim::NvimRuntime>>,
    pub ready: bool,
    pub state: crate::shared::nvim::NvimState,
    /// Identifier of the `<textarea>` field currently attached to Neovim.
    pub active_field: Option<String>,
    /// Outer focus handle held during Normal / Visual / Replace / Command mode
    /// so keystrokes route to Neovim instead of typing into `TextareaState`.
    pub focus: FocusHandle,
    pub was_focused: bool,
    /// `(text, byte_cursor)` snapshot taken on entering Insert mode so `<Esc>`
    /// replays committed edits cleanly into Neovim.
    pub insert_base: Option<(String, usize)>,
    pub flushing_insert: bool,
    pub pending_flush_text: Option<String>,
    pub display_col_anchor: Option<crate::shared::nvim::display_motion::DisplayColAnchor>,
    pub last_clipboard: Option<String>,
    pub _poll: Option<Task<()>>,
}

impl PluginNvimState {
    pub fn new(cx: &mut Context<PluginView>) -> Self {
        Self {
            runtime: None,
            ready: false,
            state: crate::shared::nvim::NvimState::default(),
            active_field: None,
            focus: cx.focus_handle(),
            was_focused: false,
            insert_base: None,
            flushing_insert: false,
            pending_flush_text: None,
            display_col_anchor: None,
            last_clipboard: None,
            _poll: None,
        }
    }
}

impl PluginView {
    /// Attaches or detaches the shared Neovim WASI runtime for `<textarea>`
    /// fields rendered inside this plugin view.
    pub fn set_nvim(
        &mut self,
        runtime: Option<Rc<dyn crate::shared::nvim::NvimRuntime>>,
        cx: &mut Context<Self>,
    ) {
        self.clear_nvim_decorations(cx);
        self.nvim.runtime = runtime;
        self.nvim.ready = self.nvim.runtime.as_ref().is_some_and(|rt| rt.is_ready());
        self.nvim.state = crate::shared::nvim::NvimState::default();
        self.nvim.active_field = None;
        self.nvim.was_focused = false;
        self.nvim.insert_base = None;
        self.nvim.flushing_insert = false;
        self.nvim.pending_flush_text = None;
        self.nvim.display_col_anchor = None;
        self.nvim.last_clipboard = None;
        self.nvim._poll = None;
        cx.notify();
    }

    fn active_textarea(&self) -> Option<(String, Entity<TextareaState>)> {
        let id = self.nvim.active_field.as_ref()?;
        match self.fields.get(id).map(|f| &f.state) {
            Some(FieldState::Area(state)) => Some((id.clone(), state.clone())),
            _ => None,
        }
    }

    fn nvim_doc_key(&self, field_id: &str) -> String {
        format!("plugin:{}:{}", self.instance, field_id)
    }

    fn clear_nvim_decorations(&self, cx: &mut Context<Self>) {
        if let Some((_, ta)) = self.active_textarea() {
            ta.update(cx, |input, cx| input.set_decorations(Vec::new(), cx));
        }
    }

    fn sync_nvim_textarea_buffer(&self, field_id: &str, ta: &Entity<TextareaState>, cx: &App) {
        let Some(rt) = &self.nvim.runtime else {
            return;
        };
        if !self.nvim.ready {
            return;
        }
        let text = ta.read(cx).value().to_string();
        let pos = crate::shared::nvim::byte_offset_to_nvim_pos(&text, ta.read(cx).cursor());
        rt.switch_document(&self.nvim_doc_key(field_id), &text, Some(pos));
    }

    /// Lazily spawns the reactive Neovim wake poller and clears stale state if
    /// the previously active `<textarea>` was removed by a plugin update.
    /// Does not mutate focus or decorations during `Render::render`.
    pub(super) fn ensure_nvim_poller(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(rt) = self.nvim.runtime.clone() else {
            return;
        };
        if self.nvim._poll.is_none() {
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
        if !self.nvim.ready && rt.is_ready() {
            self.nvim.ready = true;
        }
        if self.nvim.active_field.is_some() && self.active_textarea().is_none() {
            self.nvim.active_field = None;
            self.nvim.was_focused = false;
            self.nvim.insert_base = None;
            self.nvim.flushing_insert = false;
            self.nvim.pending_flush_text = None;
        }
    }

    /// Invoked from `TextareaState`'s `InputEvent::Focus` handler when the user
    /// clicks or tabs into a `<textarea>` field.
    pub(super) fn on_textarea_focused(
        &mut self,
        field_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ensure_nvim_poller(window, cx);
        let Some(rt) = self.nvim.runtime.clone() else {
            return;
        };
        if !self.nvim.ready {
            return;
        }
        let Some(FieldState::Area(ta)) = self.fields.get(field_id).map(|f| &f.state).cloned()
        else {
            return;
        };
        let switched = self.nvim.active_field.as_deref() != Some(field_id);
        if switched {
            if self.nvim.was_focused
                && matches!(self.nvim.state.mode, crate::shared::nvim::NvimMode::Insert)
            {
                self.flush_insert_to_nvim(rt.as_ref(), "<Esc>", cx);
            }
            self.clear_nvim_decorations(cx);
            self.nvim.active_field = Some(field_id.to_owned());
            self.nvim.insert_base = None;
            self.nvim.flushing_insert = false;
            self.nvim.pending_flush_text = None;
            self.nvim.display_col_anchor = None;
        }
        self.nvim.was_focused = true;
        if matches!(
            self.nvim.state.mode,
            crate::shared::nvim::NvimMode::Visual
                | crate::shared::nvim::NvimMode::VisualLine
                | crate::shared::nvim::NvimMode::VisualBlock
        ) {
            rt.send_input("<Esc>");
        }
        // Always sync buffer + clicked cursor offset into Neovim.
        self.sync_nvim_textarea_buffer(field_id, &ta, cx);
        if !matches!(self.nvim.state.mode, crate::shared::nvim::NvimMode::Insert) {
            window.focus(&self.nvim.focus, cx);
        }
        self.update_nvim_decorations(cx);
        cx.notify();
    }

    /// Invoked from `TextareaState`'s `InputEvent::Blur` handler. When focus
    /// genuinely left the `<textarea>` (not merely transferred to
    /// `self.nvim.focus` for Normal mode), flushes any Insert edits and clears
    /// Neovim decorations.
    pub(super) fn on_textarea_blurred(
        &mut self,
        field_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.nvim.active_field.as_deref() != Some(field_id) {
            return;
        }
        if self.nvim.focus.is_focused(window) {
            return;
        }
        if let Some(rt) = self.nvim.runtime.clone()
            && self.nvim.ready
            && matches!(self.nvim.state.mode, crate::shared::nvim::NvimMode::Insert)
        {
            self.flush_insert_to_nvim(rt.as_ref(), "<Esc>", cx);
        }
        self.clear_nvim_decorations(cx);
        self.nvim.was_focused = false;
        self.nvim.insert_base = None;
        self.nvim.flushing_insert = false;
        self.nvim.pending_flush_text = None;
        cx.notify();
    }

    /// Re-synchronizes Neovim's buffer when plugin markup or host insertions
    /// (e.g. Journal clearing `#draft` after submit, quick-tag chip clicks,
    /// wikilink/attachment insertion) programmatically mutate the active
    /// `<textarea>`.
    pub(super) fn on_textarea_external_change(&mut self, field_id: &str, cx: &mut Context<Self>) {
        if self.nvim.active_field.as_deref() != Some(field_id) || !self.nvim.ready {
            return;
        }
        let Some((_, ta)) = self.active_textarea() else {
            return;
        };
        self.nvim.insert_base = None;
        self.nvim.display_col_anchor = None;
        self.sync_nvim_textarea_buffer(field_id, &ta, cx);
        self.update_nvim_decorations(cx);
    }

    /// Intercepts keystrokes while a plugin `<textarea>` is managed by Neovim.
    pub(super) fn handle_nvim_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(rt) = self.nvim.runtime.clone() else {
            return;
        };
        if !self.nvim.ready {
            if rt.is_ready() {
                self.nvim.ready = true;
            } else {
                return;
            }
        }
        let Some((field_id, ta)) = self.active_textarea() else {
            return;
        };
        let ta_focused = ta.focus_handle(cx).is_focused(window);
        let outer_focused = self.nvim.focus.is_focused(window);
        if !ta_focused && !outer_focused {
            return;
        }
        if ta.read(cx).is_composing() {
            return;
        }
        let ks = &event.keystroke;
        // Let plugin submit shortcuts (`Ctrl+Enter` / `Cmd+Enter`) pass through
        // so Journal composer / inline edit saving keeps working in both modes.
        let is_submit = ks.key == "enter" && (ks.modifiers.control || ks.modifiers.platform);
        if is_submit {
            if matches!(self.nvim.state.mode, crate::shared::nvim::NvimMode::Insert) {
                self.flush_insert_to_nvim(rt.as_ref(), "<Esc>", cx);
            }
            self.field_changed(&field_id, cx);
            return;
        }

        let is_insert = matches!(self.nvim.state.mode, crate::shared::nvim::NvimMode::Insert);
        if is_insert {
            let is_escape =
                ks.key == "escape" || (ks.modifiers.control && (ks.key == "[" || ks.key == "c"));
            if is_escape {
                self.poll_nvim(window, cx);
                self.nvim.state.message = None;
                self.flush_insert_to_nvim(rt.as_ref(), "<Esc>", cx);
                window.prevent_default();
                cx.stop_propagation();
            }
            return;
        }

        // Normal / Visual / Replace / Command mode: forward to Neovim.
        let can_sync_clipboard = !matches!(
            self.nvim.state.mode,
            crate::shared::nvim::NvimMode::Command | crate::shared::nvim::NvimMode::Replace
        ) && self.nvim.state.showcmd.is_empty();
        let is_plain_paste = can_sync_clipboard
            && !ks.modifiers.control
            && !ks.modifiers.alt
            && !ks.modifiers.platform
            && matches!(ks.key.as_str(), "p" | "P");
        let is_register_prefix = can_sync_clipboard && ks.key_char.as_deref() == Some("\"");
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
                self.nvim.state.message = None;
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
                    self.nvim.state.message = None;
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
            rt.send_input(&keys);
            window.prevent_default();
            cx.stop_propagation();
            self.poll_nvim(window, cx);
        }
    }

    /// Synchronizes the host clipboard into Neovim's unnamed register only when
    /// the clipboard changed externally since the last yank/sync. Returns
    /// `(read_synchronously, paste_keys_sent)`.
    fn sync_host_clipboard_to_nvim(&mut self, paste_keys: Option<&str>, cx: &App) -> (bool, bool) {
        let Some(rt) = &self.nvim.runtime else {
            return (false, false);
        };
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            return (false, false);
        };
        if self.nvim.last_clipboard.as_deref() == Some(text.as_str()) {
            return (true, false);
        }
        rt.set_clipboard(&text, paste_keys);
        self.nvim.last_clipboard = Some(text);
        (true, paste_keys.is_some())
    }

    fn flush_insert_to_nvim(
        &mut self,
        rt: &dyn crate::shared::nvim::NvimRuntime,
        suffix: &str,
        cx: &App,
    ) {
        let Some((_, ta)) = self.active_textarea() else {
            return;
        };
        let current_text = ta.read(cx).value().to_string();
        let current_cursor = ta.read(cx).cursor();
        let pos = crate::shared::nvim::byte_offset_to_nvim_pos(&current_text, current_cursor);
        let unchanged = self
            .nvim
            .insert_base
            .as_ref()
            .is_some_and(|(base_text, base_cursor)| {
                *base_text == current_text && *base_cursor == current_cursor
            });
        self.nvim.insert_base = None;
        if unchanged {
            rt.send_input(suffix);
        } else {
            self.nvim.flushing_insert = true;
            self.nvim.pending_flush_text = None;
            rt.sync_text_and_input(&current_text, Some(pos), suffix);
        }
    }

    pub(super) fn poll_nvim(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(rt) = self.nvim.runtime.clone() else {
            return;
        };
        let Some((field_id, ta)) = self.active_textarea() else {
            return;
        };
        let focused = ta.focus_handle(cx).is_focused(window) || self.nvim.focus.is_focused(window);
        if !focused {
            return;
        }
        let mut changed = false;
        let prev_mode = self.nvim.state.mode;

        for event in rt.drain_events() {
            match event {
                crate::shared::nvim::NvimEvent::Ready => {
                    self.nvim.ready = true;
                    self.sync_nvim_textarea_buffer(&field_id, &ta, cx);
                    changed = true;
                }
                crate::shared::nvim::NvimEvent::StateChanged(next_state) => {
                    let entered_insert =
                        !matches!(prev_mode, crate::shared::nvim::NvimMode::Insert)
                            && matches!(next_state.mode, crate::shared::nvim::NvimMode::Insert);
                    let exited_insert = matches!(prev_mode, crate::shared::nvim::NvimMode::Insert)
                        && !matches!(next_state.mode, crate::shared::nvim::NvimMode::Insert);
                    self.nvim.state = next_state;
                    if self.nvim.flushing_insert
                        && !matches!(self.nvim.state.mode, crate::shared::nvim::NvimMode::Insert)
                    {
                        self.nvim.flushing_insert = false;
                        if let Some(pending) = self.nvim.pending_flush_text.take() {
                            self.apply_nvim_text(&field_id, &ta, pending, window, cx);
                        }
                    }
                    if entered_insert {
                        let text = ta.read(cx).value().to_string();
                        let off = crate::shared::nvim::nvim_pos_to_byte_offset(
                            &text,
                            self.nvim.state.line,
                            self.nvim.state.col,
                        );
                        self.nvim.insert_base = Some((text.clone(), off));
                        let (l, c) = line_and_column(&text, off);
                        ta.update(cx, |input, cx| {
                            input.set_cursor_position(Position::new(l, c), window, cx);
                            input.focus(window, cx);
                        });
                    } else if exited_insert {
                        window.focus(&self.nvim.focus, cx);
                        self.field_changed(&field_id, cx);
                    } else if !matches!(self.nvim.state.mode, crate::shared::nvim::NvimMode::Insert)
                    {
                        let text = ta.read(cx).value().to_string();
                        let off = crate::shared::nvim::nvim_pos_to_byte_offset(
                            &text,
                            self.nvim.state.line,
                            self.nvim.state.col,
                        );
                        let (l, c) = line_and_column(&text, off);
                        ta.update(cx, |input, cx| {
                            input.set_cursor_position(Position::new(l, c), window, cx);
                        });
                    }
                    changed = true;
                }
                crate::shared::nvim::NvimEvent::BufferTextChanged(next_text) => {
                    if self.nvim.flushing_insert {
                        self.nvim.pending_flush_text = Some(next_text);
                    } else {
                        self.apply_nvim_text(&field_id, &ta, next_text, window, cx);
                    }
                    changed = true;
                }
                crate::shared::nvim::NvimEvent::ClipboardWrite(text) => {
                    self.nvim.last_clipboard = Some(text.clone());
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
                crate::shared::nvim::NvimEvent::DisplayMotionRequest(req) => {
                    let text = ta.read(cx).value().to_string();
                    let pos = crate::shared::nvim::display_motion::resolve_display_motion(
                        ta.read(cx),
                        &text,
                        &text,
                        0,
                        &req,
                        &mut self.nvim.display_col_anchor,
                    );
                    rt.respond_display_motion(req.msgid, pos);
                }
                crate::shared::nvim::NvimEvent::WorkbenchAction(_)
                | crate::shared::nvim::NvimEvent::EditorAction(_)
                | crate::shared::nvim::NvimEvent::Error(_) => {}
            }
        }

        if changed {
            self.update_nvim_decorations(cx);
            cx.notify();
        }
    }

    fn apply_nvim_text(
        &mut self,
        field_id: &str,
        ta: &Entity<TextareaState>,
        next_text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if ta.read(cx).value().as_ref() == next_text.as_str() {
            return;
        }
        let off = crate::shared::nvim::nvim_pos_to_byte_offset(
            &next_text,
            self.nvim.state.line,
            self.nvim.state.col,
        );
        let (l, c) = line_and_column(&next_text, off);
        ta.update(cx, |input, cx| {
            input.set_value(next_text, window, cx);
            input.set_cursor_position(Position::new(l, c), window, cx);
        });
        self.field_typed(field_id, cx);
    }

    fn update_nvim_decorations(&self, cx: &mut Context<Self>) {
        let Some((_, ta)) = self.active_textarea() else {
            return;
        };
        if !self.nvim.ready || matches!(self.nvim.state.mode, crate::shared::nvim::NvimMode::Insert)
        {
            ta.update(cx, |input, cx| input.set_decorations(Vec::new(), cx));
            return;
        }
        let text = ta.read(cx).value().to_string();
        let mode = self.nvim.state.mode;
        let primary = cx.theme().primary;
        let mut decorations = Vec::new();
        if let Some(sel) = self.nvim.state.selection {
            for r in crate::shared::nvim::visual_byte_ranges(&text, mode, sel) {
                if r.start < r.end {
                    decorations.push(TextDecoration::new(
                        r,
                        HighlightStyle {
                            background_color: Some(primary.opacity(0.24)),
                            ..Default::default()
                        },
                    ));
                }
            }
        }
        if let Some(r) = crate::shared::nvim::block_cursor_byte_range(
            &text,
            self.nvim.state.line,
            self.nvim.state.col,
        ) && r.start < r.end
        {
            decorations.push(TextDecoration::new(
                r,
                crate::shared::nvim::cursor_highlight(mode, cx),
            ));
        }
        ta.update(cx, |input, cx| input.set_decorations(decorations, cx));
    }

    /// Renders an 8px block cursor overlay when the active `<textarea>` is
    /// empty or the Neovim cursor rests on an empty line in Normal / Replace
    /// mode (where `block_cursor_byte_range` returns `None`).
    pub(super) fn render_empty_line_nvim_cursor(
        &self,
        field_id: &str,
        ta: &Entity<TextareaState>,
        cx: &App,
    ) -> Option<AnyElement> {
        if !self.nvim.ready
            || !self.nvim.was_focused
            || self.nvim.active_field.as_deref() != Some(field_id)
            || matches!(self.nvim.state.mode, crate::shared::nvim::NvimMode::Insert)
        {
            return None;
        }
        let text = ta.read(cx).value().to_string();
        let line = self.nvim.state.line;
        let col = self.nvim.state.col;
        if crate::shared::nvim::block_cursor_byte_range(&text, line, col).is_some() {
            return None;
        }
        let offset = crate::shared::nvim::nvim_pos_to_byte_offset(&text, line, col);
        let input = ta.clone();
        let color = cx.theme().primary;
        let is_replace = matches!(self.nvim.state.mode, crate::shared::nvim::NvimMode::Replace);
        Some(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, cx| {
                    let Some(at) = input.read(cx).range_to_bounds(&(offset..offset)) else {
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

    /// Renders a compact Neovim command-line / mode status bar at the bottom of
    /// `PluginView` when a `<textarea>` is actively controlled by Neovim.
    pub(super) fn render_nvim_cmdline(&self, cx: &App) -> Option<AnyElement> {
        if !self.nvim.ready || !self.nvim.was_focused || self.nvim.active_field.is_none() {
            return None;
        }
        let st = &self.nvim.state;
        let text = if st.cmdline.visible {
            format!("{}{}", st.cmdline.prompt, st.cmdline.content)
        } else if let Some(msg) = &st.message
            && !msg.is_empty()
        {
            msg.clone()
        } else {
            return None;
        };
        let theme = cx.theme();
        Some(
            div()
                .w_full()
                .px_3()
                .py_1()
                .border_t_1()
                .border_color(theme.border)
                .bg(theme.muted.opacity(0.6))
                .font_family(theme.mono_font_family.clone())
                .text_xs()
                .text_color(theme.foreground)
                .child(text)
                .into_any_element(),
        )
    }
}
