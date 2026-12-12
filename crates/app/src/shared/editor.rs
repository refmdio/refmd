//! The Markdown source editor of one document: local edits are saved after a
//! short pause in typing, and changes from others are merged into the text
//! without moving the caret, waiting while an input method composes. Where
//! this device may not change the document, as for a viewer or a device with
//! limited access, the title and text are read only, with a notice.

use std::rc::Rc;
use std::time::Duration;

use futures::FutureExt as _;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::input::{
    Editor, EditorState, Enter, GutterStyle, IndentInline, Input, InputEvent, InputState,
    OutdentInline, Paste, Position, TextDecoration, TextDecorationCollection,
};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::backend::{Backend, settle, settle_in};
use super::model::ItemId;
use super::text::{line_and_column, map_offset};
use super::theme_parts::{Themed as _, ThemedText as _, editor_chain};
use crate::i18n::tr;

/// Minimum interval between consecutive live CRDT syncs during continuous
/// typing (leading edit fires immediately at 0ms; follow-up edits coalesce
/// during this cooldown and while a previous `set_text` is in flight).
pub const SAVE_DELAY: Duration = Duration::from_millis(80);

/// Something the workbench shows outside the editor.
pub enum EditorEvent {
    /// The title or text was saved.
    Saved { title_changed: bool },
    /// Saving failed with this message.
    Failed(SharedString),
    /// A workbench-level action triggered from Neovim (`:w`, `<C-w>v`, `gt`, etc.).
    NvimAction(super::nvim::NvimWorkbenchAction),
    /// An editor-local action triggered from Neovim (`zz`, `<C-e>`, `za`, etc.).
    NvimEditorAction(super::nvim::NvimEditorAction),
    /// Neovim mode, cursor, or readiness changed (refreshes the workbench status bar).
    NvimStateChanged,
    /// The user clicked in the plain Markdown body without dragging a selection.
    BodyClicked,
}

/// A plugin's command chosen in the editor's menu, which runs on the open
/// document and its selection, or on a link or tag under the caret.
#[derive(Clone, PartialEq, serde::Deserialize, gpui_kit::Action)]
#[action(namespace = plugins, no_json)]
pub struct RunPluginCommand {
    pub plugin: String,
    pub command: String,
    #[serde(default)]
    pub link: Option<String>,
    #[serde(default)]
    pub tag: Option<String>,
}

/// The plugins' commands the editor's menu offers: the plugin, the command,
/// its title, and the menu placement (`"editor"`, `"link"`, or `"tag"`).
pub type MenuCommands = Rc<dyn Fn(&App) -> Vec<(String, String, SharedString, &'static str)>>;

/// Intercepts clipboard paste in the plain Markdown editor for plugins
/// declaring `editor.paste` (docs/plugins.md, section 6.5).
pub type PasteHandler = Rc<dyn Fn(&ClipboardItem, &mut Window, &mut App) -> bool>;

/// Resolves a Neovim display-line motion (`gj`, `gk`, `g0`, `g^`, `g$`, `gm`)
/// against an attached external editor surface (such as `RenderedEditor`).
pub type DisplayMotionResolver = Rc<
    dyn Fn(
        &super::nvim::DisplayMotionRequest,
        &mut Option<super::nvim::display_motion::DisplayColAnchor>,
        &App,
    ) -> Option<(usize, usize)>,
>;

use super::lists::Key as ListKey;

pub struct DocumentEditor<B: Backend> {
    backend: Rc<B>,
    workspace: ItemId,
    resource: ItemId,
    title: Entity<InputState>,
    body: Entity<EditorState>,
    /// The marks drawn over the text: others' carets and selections, and
    /// plugins' decorations, each its own layer.
    presence_marks: Option<TextDecorationCollection>,
    /// Others' carets, drawn as bars over the text.
    carets: Vec<super::presence::CaretMark>,
    /// Latest raw peer carets, kept so remote text merges immediately
    /// reposition any caret that arrived ahead of the text update.
    remote_carets: Vec<super::presence::Caret>,
    plugin_marks: Option<TextDecorationCollection>,
    /// The ranges threads comment on.
    comment_marks: Option<TextDecorationCollection>,
    /// The language the placeholders were last given in.
    language: Option<crate::i18n::Language>,
    /// The text and title last read from or written to the backend.
    synced_text: String,
    last_body_len: usize,
    synced_title: String,
    /// Monotonic counter incremented on local title edits/renames so stale
    /// `sync_title` replies cannot overwrite a newer title.
    title_gen: u64,
    save: Option<Task<()>>,
    /// A `set_text` call is currently executing in the backend; further edits
    /// coalesce into `save_dirty` until it returns and cooldown expires.
    save_in_flight: bool,
    save_dirty: bool,
    /// A change from others arrived while text was being composed.
    remote_waiting: bool,
    /// Where the caret goes after the next merge, as after text a plugin
    /// inserted at it.
    caret_after_merge: Option<usize>,
    /// The document is being fetched, because this device did not hold it
    /// yet; nothing can be typed until it arrives.
    pending: bool,
    /// Whether `focus_title` was requested while the document was still loading.
    focus_title_on_load: bool,
    /// Whether this device may change the document.
    editable: bool,
    /// Whether line numbers are shown (only in split view, hidden in single
    /// source view).
    show_line_numbers: bool,
    applied_line_numbers: bool,
    /// The plugins' commands of the editor's menu.
    menu_commands: Option<MenuCommands>,
    /// Plugin `editor.paste` interceptor for the plain Markdown editor.
    paste_handler: Option<PasteHandler>,
    /// Optional Neovim WASI runtime shared from the workbench.
    nvim: Option<Rc<dyn super::nvim::NvimRuntime>>,
    nvim_ready: bool,
    relative_line_numbers: bool,
    nvim_state: super::nvim::NvimState,
    nvim_marks: Option<TextDecorationCollection>,
    nvim_was_focused: bool,
    /// `(text, byte_cursor)` snapshot taken when entering Insert/Replace mode
    /// so committed edits can be replayed via `nvim_input` (preserving `.`,
    /// `Ctrl-v I`, `10i-`, `cgn`, and Japanese IME commits).
    nvim_insert_base: Option<(String, usize)>,
    /// True while `<Esc>` is replaying an Insert-mode delta into Neovim;
    /// intermediate `BufferTextChanged` echoes are buffered until Normal mode
    /// arrives so GPUI never flashes partial text or triggers CRDT churn.
    nvim_flushing_insert: bool,
    nvim_pending_flush_text: Option<String>,
    /// Number of upcoming keystrokes in Insert mode that must be forwarded
    /// straight to Neovim instead of typed into GPUI (e.g. register name after
    /// `<C-r>`, or 2 digraph characters after `<C-k>`).
    nvim_insert_pending_keys: u8,
    nvim_last_clipboard: Option<String>,
    /// Focus handles of an attached rendered editor view (`outer`, `input`) so
    /// Neovim stays active and polls while the tab is in Rendered mode.
    nvim_external_focus: Option<(FocusHandle, FocusHandle)>,
    /// Display-line motion resolver for an attached rendered editor view.
    nvim_external_display_motion: Option<DisplayMotionResolver>,
    /// Persistent pixel-X anchor across consecutive `gj` / `gk` / `g$` motions.
    nvim_display_col_anchor: Option<super::nvim::display_motion::DisplayColAnchor>,
    _nvim_poll: Option<Task<()>>,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl<B: Backend> EventEmitter<EditorEvent> for DocumentEditor<B> {}

impl<B: Backend> DocumentEditor<B> {
    /// Offers plugins' commands in the editor's menu.
    pub fn set_menu_commands(&mut self, commands: MenuCommands) {
        self.menu_commands = Some(commands);
    }

    /// Sets the plugin `editor.paste` interceptor for the plain Markdown editor.
    pub fn set_paste_handler(&mut self, handler: PasteHandler) {
        self.paste_handler = Some(handler);
    }

    /// Attaches or detaches the shared Neovim WASI runtime for this editor.
    pub fn set_nvim(
        &mut self,
        runtime: Option<Rc<dyn super::nvim::NvimRuntime>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.nvim = runtime;
        self.nvim_ready = self.nvim.as_ref().is_some_and(|rt| rt.is_ready());
        self.nvim_state = super::nvim::NvimState::default();
        self.nvim_was_focused = false;
        self.nvim_insert_base = None;
        self.nvim_flushing_insert = false;
        self.nvim_pending_flush_text = None;
        self.nvim_insert_pending_keys = 0;
        self.nvim_last_clipboard = None;
        self.nvim_display_col_anchor = None;
        self._nvim_poll = None;
        if let Some(rt) = &self.nvim {
            if self.nvim_ready && !self.pending {
                let text = self.body.read(cx).value().to_string();
                let pos = super::nvim::byte_offset_to_nvim_pos(&text, self.body.read(cx).cursor());
                rt.switch_document(&self.resource.encode(), &text, Some(pos));
            }
            let mut wake = rt.subscribe_wake();
            self._nvim_poll = Some(cx.spawn_in(window, async move |this, cx| {
                use futures::StreamExt as _;
                while wake.next().await.is_some() {
                    let keep = this
                        .update_in(cx, |this, window, cx| {
                            if this.nvim.is_none() {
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
        self.nvim_external_focus = focus;
    }

    /// Registers a display-line motion resolver for an attached rendered editor
    /// so `gj`, `gk`, `g0`, `g^`, `g$`, and `gm` follow rendered visual wraps.
    pub fn set_nvim_external_display_motion(&mut self, resolver: Option<DisplayMotionResolver>) {
        self.nvim_external_display_motion = resolver;
    }

    /// Updates Neovim's UI viewport `(cols, rows)` and enables host-resolved
    /// display-line motions when the editor is laid out.
    pub fn set_nvim_viewport(&self, cols: u64, rows: u64) {
        if let Some(rt) = &self.nvim
            && self.nvim_ready
        {
            rt.set_viewport(cols, rows, true);
        }
    }

    fn sync_nvim_viewport(&self, window: &Window, cx: &App) {
        let Some(rt) = &self.nvim else {
            return;
        };
        if !self.nvim_ready {
            return;
        }
        let body = self.body.read(cx);
        let (cols, rows) = if let Some(row_bounds) = body
            .row_bounds(self.nvim_state.line)
            .or_else(|| body.row_bounds(0))
        {
            let gutter = body.text_origin_offset().unwrap_or(px(0.));
            let text_w = (row_bounds.size.width - gutter).max(px(120.));
            let line_h = body
                .range_to_bounds(&(0..0))
                .map_or(px(22.), |b| b.size.height);
            super::nvim::display_motion::estimate_viewport_cells(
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
        self.nvim.is_some()
    }

    pub fn nvim_ready(&self) -> bool {
        self.nvim.is_some() && self.nvim_ready
    }

    pub fn nvim_state(&self) -> &super::nvim::NvimState {
        &self.nvim_state
    }

    pub fn nvim_is_insert(&self) -> bool {
        self.nvim.is_some()
            && self.nvim_ready
            && matches!(self.nvim_state.mode, super::nvim::NvimMode::Insert)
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
        if let Some(rt) = &self.nvim
            && self.nvim_ready
        {
            let text = self.body.read(cx).value().to_string();
            let (line, col) = super::nvim::byte_offset_to_nvim_pos(&text, offset.min(text.len()));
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
    ) -> Option<(bool, super::nvim::NvimMode, usize, usize, &str)> {
        self.nvim.as_ref()?;
        if !self.nvim_ready {
            return Some((false, self.nvim_state.mode, 0, 0, ""));
        }
        let (line, col) = if matches!(self.nvim_state.mode, super::nvim::NvimMode::Insert) {
            let body = self.body.read(cx);
            super::nvim::byte_offset_to_nvim_pos(body.value().as_ref(), body.cursor())
        } else {
            (self.nvim_state.line, self.nvim_state.col)
        };
        Some((
            true,
            self.nvim_state.mode,
            line,
            col,
            self.nvim_state.showcmd.as_str(),
        ))
    }

    /// Syncs the host system clipboard into Neovim synchronously when available
    /// (desktop). If `paste_keys` is provided and the clipboard changed, passes
    /// them to `_G.__refmd_set_clipboard` so `setreg` completes before `p`/`P`.
    /// Returns `(sync_available, keys_already_sent)`.
    fn sync_host_clipboard_to_nvim(&mut self, paste_keys: Option<&str>, cx: &App) -> (bool, bool) {
        let Some(rt) = &self.nvim else {
            return (false, false);
        };
        if !self.nvim_ready {
            return (false, false);
        }
        if let Some(item) = cx.read_from_clipboard() {
            if let Some(text) = item.text()
                && self.nvim_last_clipboard.as_deref() != Some(text.as_str())
            {
                rt.set_clipboard(&text, paste_keys);
                self.nvim_last_clipboard = Some(text);
                return (true, paste_keys.is_some());
            }
            return (true, false);
        }
        (false, false)
    }

    fn flush_insert_to_nvim(
        &mut self,
        rt: &dyn super::nvim::NvimRuntime,
        suffix_keys: &str,
        cx: &App,
    ) {
        let (current, current_cursor) = {
            let body = self.body.read(cx);
            (body.value().to_string(), body.cursor())
        };
        if let Some((base, cursor)) = self.nvim_insert_base.take() {
            if current == base {
                if current_cursor != cursor {
                    let (line, col) =
                        super::nvim::byte_offset_to_nvim_pos(&current, current_cursor);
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
                super::nvim::protocol::insert_delta_to_nvim_input(&base, cursor, &current)
                && !delta_keys.contains("<CR>")
            {
                if suffix_keys == "<Esc>" {
                    self.nvim_flushing_insert = true;
                    self.nvim_pending_flush_text = None;
                }
                rt.send_input(&format!("{delta_keys}{suffix_keys}"));
                return;
            }
        }
        let (line, col) = super::nvim::byte_offset_to_nvim_pos(&current, current_cursor);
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

    fn nvim_is_non_insert(&self) -> bool {
        self.nvim.is_some()
            && self.nvim_ready
            && !matches!(self.nvim_state.mode, super::nvim::NvimMode::Insert)
    }

    fn update_nvim_marks(&mut self, cx: &mut Context<Self>) {
        let mut decorations = Vec::new();
        if self.nvim.is_some() && self.nvim_ready {
            let text = self.body.read(cx).value().to_string();
            let mode = self.nvim_state.mode;
            let primary = cx.theme().primary;
            let warning = cx.theme().warning;
            if !self.nvim_state.search_matches.is_empty() {
                let cursor_off = super::nvim::nvim_pos_to_byte_offset(
                    &text,
                    self.nvim_state.line,
                    self.nvim_state.col,
                );
                for range in
                    super::nvim::search_match_byte_ranges(&text, &self.nvim_state.search_matches)
                {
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
            if let Some(sel) = self.nvim_state.selection {
                for range in super::nvim::visual_byte_ranges(&text, mode, sel) {
                    decorations.push(TextDecoration::new(
                        range,
                        gpui_kit::HighlightStyle {
                            background_color: Some(primary.opacity(0.24)),
                            ..Default::default()
                        },
                    ));
                }
            }
            if !matches!(mode, super::nvim::NvimMode::Insert)
                && let Some(range) = super::nvim::block_cursor_byte_range(
                    &text,
                    self.nvim_state.line,
                    self.nvim_state.col,
                )
            {
                decorations.push(TextDecoration::new(range, mode.cursor_highlight(cx)));
            }
        }
        let layer = self.nvim_marks.take();
        if !decorations.is_empty() || layer.is_some() {
            self.nvim_marks = Some(self.set_layer(layer, decorations, cx));
        }
    }

    fn sync_nvim_buffer(&self, cx: &App) {
        if let Some(rt) = &self.nvim
            && self.nvim_ready
            && !self.pending
        {
            let text = self.body.read(cx).value().to_string();
            let pos = super::nvim::byte_offset_to_nvim_pos(&text, self.body.read(cx).cursor());
            rt.switch_document(&self.resource.encode(), &text, Some(pos));
        }
    }

    fn apply_nvim_editor_action(
        &mut self,
        action: super::nvim::NvimEditorAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use super::nvim::NvimEditorAction;
        let line = self.nvim_state.line;
        let col = self.nvim_state.col;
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
                let off = super::nvim::nvim_pos_to_byte_offset(&text, line, col);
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
                            NvimEditorAction::FoldToggle => {
                                if !body.set_folded(start_line, true, cx) {
                                    body.set_folded(start_line, false, cx);
                                }
                            }
                            _ => {}
                        }
                    }
                });
            }
        }
    }

    fn poll_nvim(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(rt) = self.nvim.clone() else {
            return;
        };
        let external_focused = self
            .nvim_external_focus
            .as_ref()
            .is_some_and(|(outer, input)| outer.is_focused(window) || input.is_focused(window));
        let source_focused =
            self.body.focus_handle(cx).is_focused(window) || self.focus.is_focused(window);
        let focused = source_focused || external_focused;
        let mut changed = false;

        if !self.nvim_ready && rt.is_ready() {
            self.nvim_ready = true;
            if focused {
                self.sync_nvim_buffer(cx);
                self.sync_nvim_viewport(window, cx);
                self.nvim_was_focused = true;
                if source_focused
                    && self.nvim_is_non_insert()
                    && self.body.focus_handle(cx).is_focused(window)
                {
                    window.focus(&self.focus, cx);
                }
            }
            changed = true;
        } else if self.nvim_ready && !focused {
            self.nvim_was_focused = false;
            return;
        } else if self.nvim_ready && focused && !self.nvim_was_focused {
            self.nvim_was_focused = true;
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
                super::nvim::NvimEvent::Ready => {
                    self.nvim_ready = true;
                    if focused {
                        self.sync_nvim_buffer(cx);
                        self.sync_nvim_viewport(window, cx);
                        self.nvim_was_focused = true;
                        if source_focused
                            && self.nvim_is_non_insert()
                            && self.body.focus_handle(cx).is_focused(window)
                        {
                            window.focus(&self.focus, cx);
                        }
                    }
                    changed = true;
                }
                super::nvim::NvimEvent::BufferTextChanged(new_text) => {
                    if self.nvim_flushing_insert {
                        self.nvim_pending_flush_text = Some(new_text);
                    } else if self.editable
                        && self.body.read(cx).value().as_ref() != new_text.as_str()
                    {
                        let offset = super::nvim::nvim_pos_to_byte_offset(
                            &new_text,
                            self.nvim_state.line,
                            self.nvim_state.col,
                        );
                        let pos = position(&new_text, offset);
                        self.body.update(cx, |body, cx| {
                            body.set_value(new_text.clone(), window, cx);
                            body.set_cursor_position(pos, window, cx);
                        });
                        // Clear `nvim_insert_base` so the accompanying `StateChanged`
                        // applies Neovim's updated cursor and re-snapshots the base.
                        self.nvim_insert_base = None;
                        self.nvim_display_col_anchor = None;
                        self.schedule_save(cx);
                        changed = true;
                    }
                }
                super::nvim::NvimEvent::StateChanged(state) => {
                    let prev_mode = self.nvim_state.mode;
                    let (line, col) = (state.line, state.col);
                    self.nvim_state = state;
                    let was_insert = matches!(prev_mode, super::nvim::NvimMode::Insert);
                    let is_insert = matches!(self.nvim_state.mode, super::nvim::NvimMode::Insert);
                    if !is_insert {
                        self.nvim_insert_pending_keys = 0;
                    }
                    if !is_insert && self.nvim_flushing_insert {
                        self.nvim_flushing_insert = false;
                        if let Some(final_text) = self.nvim_pending_flush_text.take()
                            && self.editable
                            && self.body.read(cx).value().as_ref() != final_text.as_str()
                        {
                            self.body.update(cx, |body, cx| {
                                body.set_value(final_text, window, cx);
                            });
                            self.schedule_save(cx);
                        }
                    }
                    if !is_insert || !was_insert || self.nvim_insert_base.is_none() {
                        let text = self.body.read(cx).value().to_string();
                        let offset = super::nvim::nvim_pos_to_byte_offset(&text, line, col);
                        let pos = position(&text, offset);
                        self.body.update(cx, |body, cx| {
                            body.set_cursor_position(pos, window, cx);
                        });
                        if is_insert {
                            self.nvim_insert_base = Some((text, offset));
                        } else {
                            self.nvim_insert_base = None;
                        }
                    }
                    changed = true;
                }
                super::nvim::NvimEvent::WorkbenchAction(action) => {
                    if matches!(
                        action,
                        super::nvim::NvimWorkbenchAction::Save
                            | super::nvim::NvimWorkbenchAction::SaveAndClose
                    ) {
                        self.save_now(cx);
                    }
                    cx.emit(EditorEvent::NvimAction(action));
                }
                super::nvim::NvimEvent::EditorAction(action) => {
                    if external_focused {
                        cx.emit(EditorEvent::NvimEditorAction(action));
                    } else {
                        self.apply_nvim_editor_action(action, window, cx);
                    }
                }
                super::nvim::NvimEvent::ClipboardWrite(text) => {
                    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text.clone()));
                    self.nvim_last_clipboard = Some(text);
                }
                super::nvim::NvimEvent::DisplayMotionRequest(req) => {
                    let target = if external_focused {
                        self.nvim_external_display_motion
                            .as_ref()
                            .and_then(|resolve| {
                                resolve(&req, &mut self.nvim_display_col_anchor, cx)
                            })
                    } else {
                        let body = self.body.read(cx);
                        let text = body.value();
                        super::nvim::display_motion::resolve_display_motion(
                            body,
                            text.as_ref(),
                            text.as_ref(),
                            0,
                            &req,
                            &mut self.nvim_display_col_anchor,
                        )
                    };
                    rt.respond_display_motion(req.msgid, target);
                }
                super::nvim::NvimEvent::Error(msg) => {
                    cx.emit(EditorEvent::Failed(msg.into()));
                }
            }
        }
        if changed {
            // Reconcile focus AFTER any `body.set_value` / `set_cursor_position`
            // calls (which focus `body` internally).
            if self.nvim_ready && source_focused {
                let is_insert = matches!(self.nvim_state.mode, super::nvim::NvimMode::Insert);
                if is_insert && !self.body.focus_handle(cx).is_focused(window) {
                    self.body.update(cx, |body, cx| body.focus(window, cx));
                } else if !is_insert && self.body.focus_handle(cx).is_focused(window) {
                    window.focus(&self.focus, cx);
                }
            } else if self.nvim_ready
                && external_focused
                && let Some((outer, input)) = self.nvim_external_focus.clone()
            {
                let is_insert = matches!(self.nvim_state.mode, super::nvim::NvimMode::Insert);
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

    fn handle_nvim_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.title.focus_handle(cx).is_focused(window) {
            return;
        }
        let Some(rt) = self.nvim.clone() else {
            return;
        };
        if !self.nvim_ready {
            if rt.is_ready() {
                self.nvim_ready = true;
                self.sync_nvim_buffer(cx);
            } else {
                return;
            }
        }
        if self.body.read(cx).is_composing() {
            return;
        }
        let ks = &event.keystroke;
        let is_insert = matches!(self.nvim_state.mode, super::nvim::NvimMode::Insert);
        if is_insert {
            let is_escape =
                ks.key == "escape" || (ks.modifiers.control && (ks.key == "[" || ks.key == "c"));
            if is_escape {
                self.poll_nvim(window, cx);
                self.nvim_state.message = None;
                self.nvim_insert_pending_keys = 0;
                self.flush_insert_to_nvim(rt.as_ref(), "<Esc>", cx);
                window.prevent_default();
                cx.stop_propagation();
                return;
            }
            if self.nvim_insert_pending_keys > 0 {
                if let Some(keys) = super::nvim::protocol::keystroke_to_nvim(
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
                        self.nvim_insert_pending_keys = 0;
                        self.nvim_state.mode = super::nvim::NvimMode::Command;
                    } else {
                        self.nvim_insert_pending_keys =
                            self.nvim_insert_pending_keys.saturating_sub(1);
                    }
                    self.nvim_insert_base = None;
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
                    self.nvim_insert_pending_keys = 1;
                } else if ks.key == "k" {
                    self.nvim_insert_pending_keys = 2;
                }
                let ctrl_key = format!("<C-{}>", ks.key);
                self.flush_insert_to_nvim(rt.as_ref(), &ctrl_key, cx);
                if ks.key == "o" {
                    // `<C-o>` runs one Normal-mode command (`niI`); switch
                    // optimistically so immediately following keys (e.g. `<C-o>dw`)
                    // route to Neovim instead of leaking into GPUI.
                    self.nvim_state.mode = super::nvim::NvimMode::Normal;
                    self.nvim_insert_base = None;
                }
                window.prevent_default();
                cx.stop_propagation();
                return;
            }
            return;
        }
        let in_command = matches!(self.nvim_state.mode, super::nvim::NvimMode::Command);
        let is_plain_paste = !in_command
            && !ks.modifiers.control
            && !ks.modifiers.alt
            && !ks.modifiers.platform
            && matches!(ks.key.as_str(), "p" | "P");
        let is_register_prefix = !in_command && ks.key_char.as_deref() == Some("\"");
        if is_register_prefix || is_plain_paste {
            let paste_keys = is_plain_paste
                .then(|| {
                    super::nvim::protocol::keystroke_to_nvim(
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
                    self.nvim_state.message = None;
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
                        self.nvim_state.message = None;
                    }
                    window.prevent_default();
                    cx.stop_propagation();
                    cx.spawn_in(window, async move |this, cx| {
                        let clip_text = read.await.ok().flatten().and_then(|item| item.text());
                        let _ = this.update_in(cx, |this, window, cx| {
                            if let Some(text) = clip_text
                                && this.nvim_last_clipboard.as_deref() != Some(text.as_str())
                            {
                                rt.set_clipboard(&text, Some(&keys));
                                this.nvim_last_clipboard = Some(text);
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
                                if this.nvim_last_clipboard.as_deref() != Some(text.as_str()) {
                                    rt_bg.set_clipboard(&text, None);
                                    this.nvim_last_clipboard = Some(text);
                                }
                            });
                        }
                    })
                    .detach();
                }
            }
        }
        if let Some(keys) = super::nvim::protocol::keystroke_to_nvim(
            &ks.key,
            ks.key_char.as_deref(),
            ks.modifiers.control,
            ks.modifiers.alt,
            ks.modifiers.platform,
            ks.modifiers.shift,
        ) {
            if !matches!(self.nvim_state.mode, super::nvim::NvimMode::Command) {
                self.nvim_state.message = None;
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
    fn render_empty_line_nvim_cursor(&self, cx: &App) -> Option<AnyElement> {
        self.nvim.as_ref()?;
        if !self.nvim_ready || matches!(self.nvim_state.mode, super::nvim::NvimMode::Insert) {
            return None;
        }
        let body = self.body.clone();
        let text = body.read(cx).value();
        let mode = self.nvim_state.mode;
        let is_visual_line = matches!(mode, super::nvim::NvimMode::VisualLine);

        // Empty lines covered by a Visual selection need an explicit quad
        // because there are zero characters for `TextDecoration` to highlight.
        let mut visual_empty_offsets: Vec<usize> = Vec::new();
        if let Some(sel) = self.nvim_state.selection {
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

        let cursor_offset = super::nvim::block_cursor_byte_range(
            text.as_ref(),
            self.nvim_state.line,
            self.nvim_state.col,
        )
        .is_none()
        .then(|| {
            super::nvim::nvim_pos_to_byte_offset(
                text.as_ref(),
                self.nvim_state.line,
                self.nvim_state.col,
            )
        });

        if visual_empty_offsets.is_empty() && cursor_offset.is_none() {
            return None;
        }

        let color = cx.theme().primary;
        let visual_color = color.opacity(0.24);
        let is_replace = matches!(mode, super::nvim::NvimMode::Replace);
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
        self.nvim.as_ref()?;
        if !self.nvim_ready {
            return None;
        }
        let text = if self.nvim_state.cmdline.visible {
            format!(
                "{}{}",
                self.nvim_state.cmdline.prompt, self.nvim_state.cmdline.content
            )
        } else if let Some(msg) = &self.nvim_state.message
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

impl<B: Backend> DocumentEditor<B> {
    pub fn new(
        backend: Rc<B>,
        workspace: ItemId,
        resource: ItemId,
        title: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // The desktop answers at once; the web client fills the text in when
        // its worker answers.
        let mut reply = backend.document_text(workspace, resource);
        let (text, pending) = match (&mut reply).now_or_never() {
            Some(result) => (
                result.unwrap_or_default(),
                backend.document_pending(workspace, resource),
            ),
            None => {
                cx.spawn_in(window, async move |this, cx| {
                    let result = reply.await;
                    this.update_in(cx, |this, window, cx| match result {
                        Ok(text) => this.loaded(text, window, cx),
                        Err(_) => {
                            this.pending = false;
                            cx.notify();
                        }
                    })
                    .ok();
                })
                .detach();
                (String::new(), true)
            }
        };
        let title_value = title.to_owned();
        let title = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr("common.untitled"))
                .default_value(title_value.clone())
        });
        let body_value = text.clone();
        let body = cx.new(|cx| {
            // Plain Markdown, with line numbers, highlighted as Markdown;
            // typed brackets stay as typed, as in prose.
            EditorState::new(window, cx)
                .language("markdown")
                .line_number(false)
                .folding(false)
                .auto_close(false)
                .soft_wrap(true)
                .default_value(body_value)
        });
        let subscriptions = vec![
            cx.subscribe_in(&body, window, |this, _, event, window, cx| match event {
                InputEvent::Change => {
                    let prev_len = this.last_body_len;
                    let current = this.body.read(cx).value().to_string();
                    this.last_body_len = current.len();
                    if this.editable
                        && this.body.focus_handle(cx).is_focused(window)
                        && !this.body.read(cx).is_composing()
                        && !this.nvim_is_non_insert()
                    {
                        let cursor = this.body.read(cx).cursor();
                        if let Some((closed, new_cursor)) =
                            super::lists::auto_close_fence_on_type(prev_len, &current, cursor)
                        {
                            this.last_body_len = closed.len();
                            let pos = position(&closed, new_cursor);
                            this.body.update(cx, |body, cx| {
                                body.set_value(closed, window, cx);
                                body.set_cursor_position(pos, window, cx);
                            });
                        }
                    }
                    this.schedule_save(cx);
                    if this.remote_waiting && !this.body.read(cx).is_composing() {
                        this.refresh(window, cx);
                    }
                }
                InputEvent::Blur => this.save_now(cx),
                _ => {}
            }),
            cx.subscribe_in(&title, window, |this, _, event, _, cx| match event {
                InputEvent::Change => this.schedule_save(cx),
                InputEvent::Blur => this.save_now(cx),
                _ => {}
            }),
        ];
        let mut editor = Self {
            backend,
            workspace,
            resource,
            title,
            body,
            presence_marks: None,
            carets: Vec::new(),
            remote_carets: Vec::new(),
            plugin_marks: None,
            comment_marks: None,
            last_body_len: text.len(),
            synced_text: text,
            synced_title: title_value,
            title_gen: 0,
            save: None,
            save_in_flight: false,
            save_dirty: false,
            remote_waiting: false,
            caret_after_merge: None,
            pending,
            focus_title_on_load: false,
            editable: true,
            show_line_numbers: false,
            applied_line_numbers: false,
            menu_commands: None,
            paste_handler: None,
            nvim: None,
            nvim_ready: false,
            relative_line_numbers: false,
            nvim_state: super::nvim::NvimState::default(),
            nvim_marks: None,
            nvim_was_focused: false,
            nvim_insert_base: None,
            nvim_flushing_insert: false,
            nvim_pending_flush_text: None,
            nvim_insert_pending_keys: 0,
            nvim_last_clipboard: None,
            nvim_external_focus: None,
            nvim_external_display_motion: None,
            nvim_display_col_anchor: None,
            _nvim_poll: None,
            language: None,
            focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        };
        // The title the editor opened with may be older than the document's,
        // as for a tab restored when the window opens.
        editor.sync_title(window, cx);
        editor
    }

    pub fn workspace(&self) -> ItemId {
        self.workspace
    }

    pub fn resource(&self) -> ItemId {
        self.resource
    }

    /// Whether this device may change the document.
    pub fn editable(&self) -> bool {
        self.editable
    }

    /// Whether the document's text is still being fetched from the backend.
    pub fn is_pending(&self) -> bool {
        self.pending
    }

    /// Controls whether line numbers are shown in the gutter (enabled only
    /// when this editor is part of a split view).
    pub fn set_show_line_numbers(&mut self, show: bool, cx: &mut Context<Self>) {
        if self.show_line_numbers != show {
            self.show_line_numbers = show;
            cx.notify();
        }
    }

    /// Whether relative line numbers are shown in rendered editing when Neovim
    /// mode is active.
    pub fn relative_line_numbers(&self) -> bool {
        self.relative_line_numbers
    }

    /// Enables or disables relative line numbers in rendered editing.
    pub fn set_relative_line_numbers(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.relative_line_numbers != enabled {
            self.relative_line_numbers = enabled;
            cx.notify();
        }
    }

    /// Makes the document read only, or editable again, as this device's
    /// permissions in its workspace change.
    pub fn set_editable(&mut self, editable: bool, cx: &mut Context<Self>) {
        if self.editable != editable {
            self.editable = editable;
            cx.notify();
        }
    }

    pub fn title_input(&self) -> &Entity<InputState> {
        &self.title
    }

    pub fn body(&self) -> &Entity<EditorState> {
        &self.body
    }

    /// Whether focus is in the editor body (either the `EditorState` during
    /// Insert mode or the editor wrapper during Normal/Visual/Command modes),
    /// excluding the document title field.
    pub fn is_body_focused(&self, window: &Window, cx: &App) -> bool {
        !self.title.focus_handle(cx).is_focused(window)
            && (self.body.focus_handle(cx).is_focused(window)
                || self.focus.contains_focused(window, cx))
    }

    /// Shows text that arrived after the editor opened, unless the user has
    /// started typing.
    fn loaded(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.pending = self.backend.document_pending(self.workspace, self.resource);
        cx.notify();
        if self.body.read(cx).value().is_empty() && !text.is_empty() {
            let title_focused = self.title.focus_handle(cx).is_focused(window);
            self.body
                .update(cx, |body, cx| body.set_value(text.clone(), window, cx));
            if title_focused {
                self.title.update(cx, |title, cx| title.focus(window, cx));
            }
            self.synced_text = text;
            if self.nvim_was_focused {
                self.sync_nvim_buffer(cx);
            }
            self.update_nvim_marks(cx);
            cx.notify();
        }
        if !self.pending && std::mem::take(&mut self.focus_title_on_load) {
            self.title.update(cx, |title, cx| title.focus(window, cx));
        }
    }

    /// Stores others' raw carets and renders their selection/caret layers
    /// against the current document text.
    pub fn set_presence_carets(
        &mut self,
        carets: Vec<super::presence::Caret>,
        cx: &mut Context<Self>,
    ) {
        self.remote_carets = carets;
        self.refresh_presence_marks(cx);
    }

    fn refresh_presence_marks(&mut self, cx: &mut Context<Self>) {
        let text = self.body.read(cx).value().to_string();
        let decorations = super::presence::decorations(&text, 0, &self.remote_carets, cx);
        let marks = super::presence::caret_marks(&text, 0, &self.remote_carets, cx);
        self.set_presence_marks(decorations, marks, cx);
    }

    /// Draws others' selections over the text, and their carets as bars.
    pub fn set_presence_marks(
        &mut self,
        marks: Vec<TextDecoration>,
        carets: Vec<super::presence::CaretMark>,
        cx: &mut Context<Self>,
    ) {
        let layer = self.presence_marks.take();
        self.presence_marks = Some(self.set_layer(layer, marks, cx));
        if self.carets != carets {
            self.carets = carets;
            cx.notify();
        }
    }

    /// Others' carets, as drawn over the text.
    pub fn carets(&self) -> &[super::presence::CaretMark] {
        &self.carets
    }

    /// Draws plugins' decorations over the text.
    pub fn set_plugin_marks(&mut self, marks: Vec<TextDecoration>, cx: &mut Context<Self>) {
        let layer = self.plugin_marks.take();
        self.plugin_marks = Some(self.set_layer(layer, marks, cx));
    }

    /// The ranges of others' selections, and of plugins' decorations, as
    /// drawn now.
    pub fn presence_ranges(&self, cx: &App) -> Vec<std::ops::Range<usize>> {
        self.presence_marks
            .as_ref()
            .map(|layer| layer.get_ranges(cx))
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub fn plugin_ranges(&self, cx: &App) -> Vec<std::ops::Range<usize>> {
        self.plugin_marks
            .as_ref()
            .map(|layer| layer.get_ranges(cx))
            .unwrap_or_default()
    }

    /// Marks the ranges threads comment on, in characters: a background
    /// and an underline in the `warning` token, stronger for the thread the
    /// reader is on.
    pub fn set_comment_marks(&mut self, marks: &[super::comments::Mark], cx: &mut Context<Self>) {
        let text = self.body.read(cx).value();
        let warning = cx.theme().warning;
        let decorations = marks
            .iter()
            .map(|mark| {
                TextDecoration::new(
                    super::comments::byte_range(&text, &mark.range),
                    gpui_kit::HighlightStyle {
                        background_color: Some(warning.opacity(if mark.active {
                            0.4
                        } else {
                            0.18
                        })),
                        underline: Some(gpui_kit::UnderlineStyle {
                            thickness: px(1.),
                            color: Some(warning),
                            wavy: false,
                        }),
                        ..Default::default()
                    },
                )
            })
            .collect();
        let layer = self.comment_marks.take();
        self.comment_marks = Some(self.set_layer(layer, decorations, cx));
    }

    /// The ranges of the comment marks, as drawn now, in bytes.
    pub fn comment_ranges(&self, cx: &App) -> Vec<std::ops::Range<usize>> {
        self.comment_marks
            .as_ref()
            .map(|layer| layer.get_ranges(cx))
            .unwrap_or_default()
    }

    /// The characters selected in the text, if any.
    pub fn selected_chars(&self, cx: &App) -> Option<std::ops::Range<usize>> {
        let body = self.body.read(cx);
        let range = super::comments::char_range(&body.value(), &body.selected_range());
        (!range.is_empty()).then_some(range)
    }

    /// Places the caret where a plugin opened the document (docs/plugins.md,
    /// section 2.4), selecting what it asked, and scrolls it into view.
    pub fn reveal_position(
        &mut self,
        position: &crate::shared::plugins::Position,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.body.update(cx, |body, cx| {
            let text = body.value().to_string();
            let caret = position.offset_in(&text);
            let (line, column) = crate::shared::text::line_and_column(&text, caret);
            body.set_cursor_position(Position::new(line, column), window, cx);
            if let Some((start, end)) = position.select {
                let bound = |offset: usize| {
                    let mut offset = offset.min(text.len());
                    while !text.is_char_boundary(offset) {
                        offset -= 1;
                    }
                    offset
                };
                let (start, end) = (bound(start), bound(end));
                body.set_selected_range(start.min(end)..start.max(end), cx);
            }
        });
    }

    /// Selects the characters `range` of the text and scrolls them into
    /// view, without taking focus.
    pub fn reveal(
        &mut self,
        range: std::ops::Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.body.update(cx, |body, cx| {
            let text = body.value();
            let bytes = super::comments::byte_range(&text, &range);
            let (line, column) = crate::shared::text::line_and_column(&text, bytes.start);
            body.set_cursor_position(Position::new(line, column), window, cx);
            body.set_selected_range(bytes, cx);
        });
    }

    fn set_layer(
        &mut self,
        layer: Option<TextDecorationCollection>,
        marks: Vec<TextDecoration>,
        cx: &mut Context<Self>,
    ) -> TextDecorationCollection {
        match layer {
            Some(layer) => {
                layer.set(marks, cx);
                layer
            }
            None => self
                .body
                .update(cx, |body, cx| body.create_decorations_collection(marks, cx)),
        }
    }

    /// Places the caret at `point` of the text, where something dragged over
    /// it was dropped; elsewhere the caret stays.
    pub fn place_caret_at(&mut self, point: Point<Pixels>, cx: &mut Context<Self>) {
        if let Some(gpui_kit::component::input::InputHit {
            area: gpui_kit::component::input::InputHitArea::Text { offset, .. },
            ..
        }) = self.body.read(cx).hit_test(point)
        {
            self.body
                .update(cx, |body, cx| body.set_selected_range(offset..offset, cx));
        }
    }

    /// Inserts text at the caret, as a change of the document.
    pub fn insert_at_cursor(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editable {
            return;
        }
        let current = self.body.read(cx).value().to_string();
        let mut cursor = self.body.read(cx).cursor().min(current.len());
        while !current.is_char_boundary(cursor) {
            cursor -= 1;
        }
        let updated = format!("{}{text}{}", &current[..cursor], &current[cursor..]);
        let caret = position(&updated, cursor + text.len());
        self.body.update(cx, |body, cx| {
            body.set_value(updated.clone(), window, cx);
            body.set_cursor_position(caret, window, cx);
        });
        self.save_now(cx);
    }

    /// Moves the caret to the start of a line and focuses the text, as the
    /// outline does for a heading.
    pub fn go_to_line(&mut self, line: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.body.update(cx, |body, cx| {
            body.set_cursor_position(Position::new(line as u32, 0), window, cx);
            body.focus(window, cx);
        });
    }

    /// The current byte offset of the source editor's caret.
    pub fn cursor_offset(&self, cx: &App) -> usize {
        self.body.read(cx).cursor()
    }

    /// The current byte length of the document text.
    pub fn text_len(&self, cx: &App) -> usize {
        self.body.read(cx).value().len()
    }

    /// Inserts the link of an attachment at the caret as a paragraph of its
    /// own, which previews and rendered editing draw as a block: an image as
    /// the image, another file as its card.
    pub fn insert_attachment_link(
        &mut self,
        link: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cursor = self.body.read(cx).cursor();
        self.insert_attachment_link_at(cursor, link, window, cx);
    }

    /// Inserts an attachment link at byte offset `at` of the document text.
    pub fn insert_attachment_link_at(
        &mut self,
        at: usize,
        link: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.editable {
            return;
        }
        let current = self.body.read(cx).value().to_string();
        let mut cursor = at.min(current.len());
        while !current.is_char_boundary(cursor) {
            cursor -= 1;
        }
        let (updated, after) = as_paragraph(&current, cursor, link);
        let caret = position(&updated, after);
        self.body.update(cx, |body, cx| {
            body.set_value(updated.clone(), window, cx);
            body.set_cursor_position(caret, window, cx);
        });
        self.save_now(cx);
    }

    /// Reads images or files from the clipboard and attaches them at
    /// `at_offset` (or the source caret when `None`). Returns `true` when the
    /// clipboard synchronously provided attachments and the caller should stop
    /// `Paste` propagation; on Web, starts an asynchronous clipboard read for
    /// images without blocking standard text paste.
    pub fn paste_clipboard_attachments(
        &mut self,
        at_offset: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.editable || self.backend.features().guest {
            return false;
        }
        if let Some(item) = cx.read_from_clipboard() {
            if at_offset.is_none()
                && let Some(handler) = self.paste_handler.clone()
                && handler(&item, window, cx)
            {
                return true;
            }
            let attachments = clipboard_attachments_from(&item);
            if attachments.is_empty() {
                return false;
            }
            self.attach_pasted_items(attachments, at_offset, window, cx);
            return true;
        }
        // Web: synchronous clipboard read is always None; start the async read
        // inside the same user activation so the browser grants access.
        let read = cx.read_from_clipboard_async();
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Some(item)) = read.await else {
                return;
            };
            this.update_in(cx, |this, window, cx| {
                if at_offset.is_none()
                    && let Some(handler) = this.paste_handler.clone()
                    && handler(&item, window, cx)
                {
                    return;
                }
                let attachments = clipboard_attachments_from(&item);
                if attachments.is_empty() {
                    return;
                }
                this.attach_pasted_items(attachments, at_offset, window, cx);
            })
            .ok();
        })
        .detach();
        false
    }

    pub(crate) fn attach_pasted_items(
        &mut self,
        items: Vec<(String, Vec<u8>)>,
        at_offset: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = self.workspace;
        let resource = self.resource;
        let backend = self.backend.clone();
        cx.spawn_in(window, async move |this, cx| {
            let mut next_offset = at_offset;
            for (name, bytes) in items {
                let result = backend
                    .attach_bytes(workspace, resource, name.clone(), bytes)
                    .await;
                let ok = this.update_in(cx, |this, window, cx| match result {
                    Ok((_, relative_path)) => {
                        let link = super::preview::attachment_link(&name, &relative_path);
                        let before_len = this.body.read(cx).value().len();
                        let pos = next_offset.unwrap_or_else(|| this.body.read(cx).cursor());
                        this.insert_attachment_link_at(pos, &link, window, cx);
                        if let Some(offset) = next_offset {
                            let added = this.body.read(cx).value().len().saturating_sub(before_len);
                            next_offset = Some(offset + added);
                        }
                    }
                    Err(error) => cx.emit(EditorEvent::Failed(error.into())),
                });
                if ok.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Continues, ends, indents, or outdents the Markdown list item or quote
    /// at the caret, for Enter, Tab, and Shift+Tab (`shared::lists`).
    fn list_key(&mut self, key: ListKey, window: &mut Window, cx: &mut Context<Self>) -> bool {
        // Enter and Tab choose a suggestion while the list of them shows.
        if self.body.read(cx).completion_menu_state().open {
            return false;
        }
        if !self.editable {
            return false;
        }
        let handled = super::lists::apply(&self.body, key, window, cx);
        if handled {
            self.schedule_save(cx);
        }
        handled
    }

    /// Replaces the text, as an edit of the document, and saves it after a
    /// pause; rendered editing writes its changes this way.
    pub fn replace_text(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editable || self.body.read(cx).value() == text.as_str() {
            return;
        }
        self.body
            .update(cx, |body, cx| body.set_value(text, window, cx));
        self.schedule_save(cx);
    }

    /// The selection in the text as character offsets: where it starts, and
    /// the caret.
    pub fn selection(&self, cx: &App) -> (usize, usize) {
        let body = self.body.read(cx);
        let value = body.value();
        let range = body.selected_range();
        let cursor = body.cursor();
        let anchor = if cursor == range.start {
            range.end
        } else {
            range.start
        };
        (
            super::presence::char_offset(&value, anchor),
            super::presence::char_offset(&value, cursor),
        )
    }

    /// Moves focus to the title, for a document just created.
    pub fn focus_title(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending {
            self.focus_title_on_load = true;
        } else {
            self.title.update(cx, |title, cx| title.focus(window, cx));
        }
    }

    fn schedule_save(&mut self, cx: &mut Context<Self>) {
        // Leading + trailing throttle with in-flight backpressure:
        // - Idle -> first edit syncs immediately (0ms) and starts an 80ms cooldown.
        // - During cooldown or in-flight `set_text` -> coalesce into `save_dirty`.
        if self.save_in_flight || self.save.is_some() {
            self.save_dirty = true;
            return;
        }
        self.save_now(cx);
        self.start_save_cooldown(cx);
    }

    fn start_save_cooldown(&mut self, cx: &mut Context<Self>) {
        self.save = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DELAY).await;
            this.update(cx, |this, cx| {
                this.save = None;
                if this.save_dirty && !this.save_in_flight {
                    this.save_dirty = false;
                    this.save_now(cx);
                    this.start_save_cooldown(cx);
                }
            })
            .ok();
        }));
    }

    /// Saves the title and text now if they changed.
    pub fn save_now(&mut self, cx: &mut Context<Self>) {
        self.save = None;
        self.save_dirty = false;
        if !self.editable {
            return;
        }
        let text = self.body.read(cx).value().to_string();
        let title = self.title.read(cx).value().trim().to_owned();
        if text != self.synced_text {
            if self.save_in_flight {
                self.save_dirty = true;
            } else {
                self.save_in_flight = true;
                let reply = self
                    .backend
                    .set_text(self.workspace, self.resource, text.clone());
                settle(self, cx, reply, move |this, result, cx| {
                    this.save_in_flight = false;
                    match result {
                        Ok(()) => {
                            this.synced_text = text;
                            cx.emit(EditorEvent::Saved {
                                title_changed: false,
                            });
                        }
                        Err(error) => cx.emit(EditorEvent::Failed(error.into())),
                    }
                    if this.save_dirty && this.save.is_none() {
                        this.save_dirty = false;
                        this.save_now(cx);
                        this.start_save_cooldown(cx);
                    }
                });
            }
        }
        if title != self.synced_title {
            self.title_gen = self.title_gen.wrapping_add(1);
            let reply = self
                .backend
                .rename(self.workspace, self.resource, title.clone());
            settle(self, cx, reply, move |this, result, cx| match result {
                Ok(()) => {
                    this.synced_title = title;
                    cx.emit(EditorEvent::Saved {
                        title_changed: true,
                    });
                }
                Err(error) => cx.emit(EditorEvent::Failed(error.into())),
            });
        }
    }

    /// Applies body text just saved in another pane of the same document
    /// directly in memory, avoiding redundant backend queries on every save.
    pub fn sync_saved_text(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.merge_text(text, window, cx);
    }

    /// Merges the document's current body text only (without re-querying the
    /// workspace document list for title changes), used on high-frequency live
    /// remote edits so the receiving worker isn't flooded with list queries.
    pub fn refresh_body(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.body.read(cx).is_composing() {
            // Replacing the text would end the composition; wait for it.
            self.remote_waiting = true;
            return;
        }
        self.remote_waiting = false;
        if self.save.is_some() || self.save_dirty {
            self.save_now(cx);
        }
        let reply = self.backend.document_text(self.workspace, self.resource);
        settle_in(self, window, cx, reply, |this, result, window, cx| {
            if let Ok(text) = result {
                // If the user typed locally while `document_text` was in flight,
                // do not overwrite those unsaved keystrokes with older backend text.
                let has_unsaved_local = this.caret_after_merge.is_none()
                    && (this.save.is_some()
                        || this.save_dirty
                        || this.save_in_flight
                        || this.body.read(cx).value().as_ref() != this.synced_text.as_str());
                if has_unsaved_local {
                    this.remote_waiting = true;
                    return;
                }
                this.merge_text(text, window, cx);
            }
        });
    }

    /// Merges the document's current state, after changes from others,
    /// keeping the caret where it was in the text around it.
    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_body(window, cx);
        if !self.remote_waiting {
            self.sync_title(window, cx);
        }
    }

    /// Shows the document's current title, unless the user is editing it.
    fn sync_title(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let title_version = self.title_gen;
        let reply = self.backend.documents(self.workspace);
        settle_in(self, window, cx, reply, move |this, result, window, cx| {
            if this.title_gen != title_version {
                return;
            }
            let title = result.ok().and_then(|documents| {
                documents
                    .into_iter()
                    .find(|document| document.resource == this.resource)
                    .map(|document| document.title)
            });
            if let Some(title) = title
                && title != this.synced_title
                && !this.title.focus_handle(cx).is_focused(window)
            {
                this.title
                    .update(cx, |input, cx| input.set_value(title.clone(), window, cx));
                this.synced_title = title;
                cx.notify();
            }
        });
    }

    /// Shows the document as it is now, with the caret at `offset` of its
    /// text, as after text a plugin inserted at the caret.
    pub fn place_caret_after_refresh(
        &mut self,
        offset: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.caret_after_merge = Some(offset);
        self.refresh(window, cx);
    }

    fn merge_text(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.pending = self.backend.document_pending(self.workspace, self.resource);
        if self.body.read(cx).is_composing() {
            self.remote_waiting = true;
            return;
        }
        let current = self.body.read(cx).value().to_string();
        let text_changed = text != current;
        if text_changed {
            let focused = self.body.focus_handle(cx).is_focused(window);
            let cursor = map_offset(&current, &text, self.body.read(cx).cursor());
            let value = text.clone();
            self.body.update(cx, |body, cx| {
                body.set_value(value.clone(), window, cx);
                if focused {
                    body.set_cursor_position(position(&value, cursor), window, cx);
                }
            });
        }
        if let Some(caret) = self.caret_after_merge.take() {
            let mut caret = caret.min(text.len());
            while !text.is_char_boundary(caret) {
                caret -= 1;
            }
            self.body.update(cx, |body, cx| {
                body.set_cursor_position(position(&text, caret), window, cx)
            });
        }
        self.synced_text = text;
        let in_nvim_insert = self.nvim.is_some()
            && self.nvim_ready
            && matches!(self.nvim_state.mode, super::nvim::NvimMode::Insert);
        // Never let unfocused panes push to the shared NvimRuntime, and never
        // push the user's own auto-save echo mid-Insert (`flush_insert_to_nvim`
        // owns syncing Insert-mode edits so `nvim_insert_base` stays accurate).
        if self.nvim_was_focused {
            if !in_nvim_insert {
                self.sync_nvim_buffer(cx);
            } else if text_changed {
                let new_cursor = self.body.read(cx).cursor();
                let new_val = self.body.read(cx).value().to_string();
                self.sync_nvim_buffer(cx);
                self.nvim_insert_base = Some((new_val, new_cursor));
            }
        }
        if text_changed && !self.remote_carets.is_empty() {
            self.refresh_presence_marks(cx);
        }
        self.update_nvim_marks(cx);
        cx.notify();
    }
}

/// Extracts attachable images (and on native targets, copied files) from a
/// clipboard item.
pub(crate) fn clipboard_attachments_from(item: &ClipboardItem) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    for entry in item.entries() {
        match entry {
            ClipboardEntry::Image(image) if !image.bytes.is_empty() => {
                out.push((
                    pasted_image_name(image.format).to_owned(),
                    image.bytes.clone(),
                ));
            }
            #[cfg(not(target_arch = "wasm32"))]
            ClipboardEntry::ExternalPaths(paths) => {
                for path in paths.paths() {
                    if path.is_file()
                        && let Ok(bytes) = std::fs::read(path)
                        && !bytes.is_empty()
                    {
                        let name = path
                            .file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "attachment".to_owned());
                        out.push((name, bytes));
                    }
                }
            }
            _ => {}
        }
    }
    out
}

fn pasted_image_name(format: ImageFormat) -> &'static str {
    match format {
        ImageFormat::Png => "pasted-image.png",
        ImageFormat::Jpeg => "pasted-image.jpg",
        ImageFormat::Webp => "pasted-image.webp",
        ImageFormat::Gif => "pasted-image.gif",
        ImageFormat::Svg => "pasted-image.svg",
        ImageFormat::Bmp => "pasted-image.bmp",
        ImageFormat::Tiff => "pasted-image.tiff",
        ImageFormat::Ico => "pasted-image.ico",
        _ => "pasted-image.png",
    }
}

/// `text` with `block` inserted at byte offset `at` as a paragraph of its
/// own, separated from the text around it by blank lines, and the offset
/// after it, where the next paragraph starts.
fn as_paragraph(text: &str, at: usize, block: &str) -> (String, usize) {
    let (before, after) = text.split_at(at);
    let lead = if before.is_empty() || before.ends_with("\n\n") {
        ""
    } else if before.ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    };
    let trail = if after.starts_with("\n\n") {
        ""
    } else if after.starts_with('\n') || after.is_empty() {
        "\n"
    } else {
        "\n\n"
    };
    let end = before.len() + lead.len() + block.len();
    let next = end + if after.is_empty() { 1 } else { 2 };
    (format!("{before}{lead}{block}{trail}{after}"), next)
}

/// The notice above a document this device may read but not change.
pub fn read_only_notice(cx: &App) -> AnyElement {
    let notice = tr("editor.read_only");
    div()
        .id("read-only-notice")
        .role(Role::Status)
        .aria_label(notice.clone())
        .test_support()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(notice)
        .into_any_element()
}

fn position(text: &str, offset: usize) -> Position {
    let (line, column) = line_and_column(text, offset);
    Position::new(line, column)
}

impl<B: Backend> Focusable for DocumentEditor<B> {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl<B: Backend> DocumentEditor<B> {
    /// Words its placeholders in the interface's language, once it changed.
    pub fn follow_language(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let language = crate::i18n::current();
        if self.language != Some(language) {
            self.language = Some(language);
            self.title.update(cx, |title, cx| {
                title.set_placeholder(tr("common.untitled"), window, cx)
            });
        }
    }
}

impl<B: Backend> Render for DocumentEditor<B> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.follow_language(window, cx);
        if self.nvim_ready
            && (self.body.focus_handle(cx).is_focused(window) || self.focus.is_focused(window))
        {
            self.sync_nvim_viewport(window, cx);
        }
        if self.applied_line_numbers != self.show_line_numbers {
            let show = self.show_line_numbers;
            self.applied_line_numbers = show;
            self.body
                .update(cx, |body, cx| body.set_line_number(show, window, cx));
        }
        if self.pending {
            // The text arrives asynchronously; nothing can be typed before.
            return v_flex()
                .id("document-editor")
                .track_focus(&self.focus)
                .size_full()
                .px_6()
                .pt_4()
                .child(
                    h_flex()
                        .gap_2()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(Spinner::new().color(cx.theme().muted_foreground))
                        .child(tr("editor.loading")),
                );
        }
        let chain = editor_chain("source");
        // The title above the text, as its first heading, in a column of a
        // readable width.
        let column = v_flex()
            .size_full()
            .min_h_0()
            .max_w(rems(super::panes::READABLE))
            .px_8()
            .pt_8()
            .pb_2()
            .gap_3()
            .when(!self.editable, |this| this.child(read_only_notice(cx)))
            .child(
                div()
                    // Enter in the title goes on to the text, and ends
                    // there: a single-line field passes Enter on, which the
                    // browser would turn into a line break in the text that
                    // has focus by then.
                    .capture_action(cx.listener(|this, action: &Enter, window, cx| {
                        if action.secondary || this.title.read(cx).is_composing() {
                            return;
                        }
                        cx.stop_propagation();
                        this.save_now(cx);
                        if this.nvim_is_non_insert() {
                            this.nvim_state.message = None;
                            window.focus(&this.focus, cx);
                        } else {
                            this.body.update(cx, |body, cx| body.focus(window, cx));
                        }
                    }))
                    .child(title_field(&self.title, self.editable)),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            if this.nvim_is_non_insert()
                                && let Some(rt) = this.nvim.clone()
                            {
                                this.nvim_state.message = None;
                                if matches!(
                                    this.nvim_state.mode,
                                    super::nvim::NvimMode::Visual
                                        | super::nvim::NvimMode::VisualLine
                                        | super::nvim::NvimMode::VisualBlock
                                ) {
                                    rt.send_input("<Esc>");
                                }
                                let text = this.body.read(cx).value().to_string();
                                let cursor = this.body.read(cx).cursor();
                                let (line, col) =
                                    super::nvim::byte_offset_to_nvim_pos(&text, cursor);
                                rt.set_cursor(line, col);
                                window.focus(&this.focus, cx);
                                this.poll_nvim(window, cx);
                            }
                        }),
                    )
                    .children(self.render_empty_line_nvim_cursor(cx))
                    .child(
                        Editor::new(&self.body)
                            .when(self.show_line_numbers, |ed| {
                                ed.gutter_style(line_numbers(cx))
                            })
                            .when(!self.show_line_numbers, |ed| {
                                ed.gutter_style(GutterStyle::default().with_gap(px(0.)))
                            })
                            // Its usual commands, and commenting on the
                            // selection.
                            .context_menu({
                                let body = self.body.clone();
                                let commands = self.menu_commands.clone();
                                move |menu, _, cx| {
                                    let capabilities = body.read(cx).context_menu_capabilities();
                                    let mut menu =
                                        gpui_kit::component::input::default_context_menu(
                                            menu,
                                            capabilities,
                                        )
                                        .separator()
                                        .menu(
                                            tr("comments.add"),
                                            Box::new(super::comments_host::AddComment),
                                        );
                                    // And plugins' commands on the text, link, or tag under the caret.
                                    let offered = commands
                                        .as_ref()
                                        .map(|commands| commands(cx))
                                        .unwrap_or_default();
                                    let text = body.read(cx).value().to_string();
                                    let cursor = body.read(cx).cursor().min(text.len());
                                    let link = link_at(&text, cursor);
                                    let tag = tag_at(&text, cursor);
                                    let matching: Vec<_> = offered
                                        .into_iter()
                                        .filter_map(|(plugin, command, title, place)| match place {
                                            "editor" => Some((
                                                title,
                                                RunPluginCommand {
                                                    plugin,
                                                    command,
                                                    link: None,
                                                    tag: None,
                                                },
                                            )),
                                            "link" => link.as_ref().map(|link| {
                                                (
                                                    title,
                                                    RunPluginCommand {
                                                        plugin,
                                                        command,
                                                        link: Some(link.clone()),
                                                        tag: None,
                                                    },
                                                )
                                            }),
                                            "tag" => tag.as_ref().map(|tag| {
                                                (
                                                    title,
                                                    RunPluginCommand {
                                                        plugin,
                                                        command,
                                                        link: None,
                                                        tag: Some(tag.clone()),
                                                    },
                                                )
                                            }),
                                            _ => None,
                                        })
                                        .collect();
                                    if !matching.is_empty() {
                                        menu = menu.separator();
                                    }
                                    for (title, action) in matching {
                                        menu = menu.menu(title, Box::new(action));
                                    }
                                    menu
                                }
                            })
                            .readonly(!self.editable || self.nvim_is_non_insert())
                            .h_full()
                            .appearance(false)
                            .themed_text(&chain, cx)
                            .aria_label(tr("editor.text")),
                    )
                    .relative()
                    .child(super::presence::caret_layer(
                        &self.body,
                        self.carets.clone(),
                    ))
                    // Before the text area takes them: Enter, Tab, and
                    // Shift+Tab in Markdown lists and quotes.
                    .capture_action(cx.listener(|this, action: &Enter, window, cx| {
                        if !this.nvim_is_non_insert()
                            && !action.secondary
                            && !action.shift
                            && this.list_key(ListKey::Enter, window, cx)
                        {
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(cx.listener(|this, _: &IndentInline, window, cx| {
                        if !this.nvim_is_non_insert() && this.list_key(ListKey::Indent, window, cx)
                        {
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(cx.listener(|this, _: &OutdentInline, window, cx| {
                        if !this.nvim_is_non_insert() && this.list_key(ListKey::Outdent, window, cx)
                        {
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(cx.listener(|this, _: &Paste, window, cx| {
                        if !this.nvim_is_non_insert()
                            && this.paste_clipboard_attachments(None, window, cx)
                        {
                            cx.stop_propagation();
                        }
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            if !this.nvim_is_non_insert()
                                && this.body.read(cx).selected_range().is_empty()
                            {
                                cx.emit(EditorEvent::BodyClicked);
                            }
                        }),
                    ),
            );
        v_flex()
            .id("document-editor")
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.handle_nvim_key(event, window, cx);
            }))
            .relative()
            .size_full()
            .min_h_0()
            .items_center()
            .themed(&chain, cx)
            .child(column)
            .children(self.render_nvim_cmdline(cx))
    }
}

/// A document's title as its first heading, above its text, which renames
/// the document as it is typed.
pub fn title_field(title: &Entity<InputState>, editable: bool) -> Input {
    Input::new(title)
        .id("document-title")
        .readonly(!editable)
        .appearance(false)
        // As tall as a line of its text, so that descenders show, and a
        // target of at least 24 pixels (WCAG 2.5.8).
        .h(rems(1.618 * 1.3))
        .text_size(rems(1.618))
        .line_height(relative(1.3))
        .font_weight(FontWeight::BOLD)
        .aria_label(tr("editor.title"))
}

/// The space between plain Markdown's line numbers and its text, in rem.
pub const GUTTER_GAP: f32 = 1.75;

/// How plain Markdown's line numbers are drawn: in the `muted.foreground`
/// token, or as rules on `line-number` say (themes section 3.1).
fn line_numbers(cx: &App) -> GutterStyle {
    let (color, family, size) = super::theme_parts::line_numbers(cx);
    let mut style = GutterStyle::default().with_gap(rems(GUTTER_GAP));
    if let Some(color) = color {
        style = style.with_line_number_color(color);
    }
    if let Some(family) = family {
        style = style.with_line_number_font_family(family);
    }
    if let Some(size) = size {
        style = style.with_line_number_font_size(size);
    }
    style
}

/// The URL or wiki target of a Markdown link covering `offset`, if any.
fn link_at(text: &str, offset: usize) -> Option<String> {
    let line_start = text[..offset].rfind('\n').map_or(0, |i| i + 1);
    let line_end = text[offset..].find('\n').map_or(text.len(), |i| offset + i);
    let line = &text[line_start..line_end];
    let pos = offset.saturating_sub(line_start);
    let mut scan = 0;
    while let Some(open) = line[scan..].find('[') {
        let start = scan + open;
        if let Some(mid) = line[start + 1..].find("](") {
            let url_start = start + 1 + mid + 2;
            if let Some(close) = line[url_start..].find(')') {
                let end = url_start + close + 1;
                if pos >= start && pos <= end {
                    let url = line[url_start..url_start + close].trim();
                    if !url.is_empty() {
                        return Some(url.to_owned());
                    }
                }
                scan = end;
                continue;
            }
        }
        scan = start + 1;
    }
    let mut scan = 0;
    while let Some(open) = line[scan..].find("[[") {
        let start = scan + open;
        if let Some(close) = line[start + 2..].find("]]") {
            let end = start + 2 + close + 2;
            if pos >= start && pos <= end {
                let inner = &line[start + 2..start + 2 + close];
                let target = inner.split('|').next().unwrap_or(inner).trim();
                if !target.is_empty() {
                    return Some(target.to_owned());
                }
            }
            scan = end;
            continue;
        }
        scan = start + 2;
    }
    None
}

/// The `#tag` covering `offset`, without its `#`, if any.
fn tag_at(text: &str, offset: usize) -> Option<String> {
    let is_tag_char = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '/');
    let mut start = offset.min(text.len());
    while start > 0 {
        let prev = text[..start].chars().next_back()?;
        if is_tag_char(prev) {
            start -= prev.len_utf8();
        } else {
            break;
        }
    }
    if start == 0 || !text[..start].ends_with('#') {
        return None;
    }
    let before_hash = start - 1;
    if before_hash > 0 {
        let prev = text[..before_hash].chars().next_back()?;
        if is_tag_char(prev) || prev == '#' {
            return None;
        }
    }
    let mut end = offset.min(text.len());
    while end < text.len() {
        let next = text[end..].chars().next()?;
        if is_tag_char(next) {
            end += next.len_utf8();
        } else {
            break;
        }
    }
    let tag = &text[start..end];
    (!tag.is_empty()).then(|| tag.to_owned())
}

#[cfg(test)]
mod paragraph_tests {
    use super::as_paragraph;

    #[test]
    fn images_are_inserted_as_paragraphs_of_their_own() {
        let image = "![a.png](./attachments/a.png)";
        // Into an empty document.
        assert_eq!(
            as_paragraph("", 0, image),
            (format!("{image}\n"), image.len() + 1)
        );
        // Right after a line of text, as after typing it.
        let (text, next) = as_paragraph("Look:", 5, image);
        assert_eq!(text, format!("Look:\n\n{image}\n"));
        assert_eq!(&text[next..], "");
        // In the middle of a line, which it splits.
        let (text, next) = as_paragraph("before after", 7, image);
        assert_eq!(text, format!("before \n\n{image}\n\nafter"));
        assert_eq!(&text[next..], "after");
        // Between paragraphs, adding no more blank lines than needed.
        let (text, next) = as_paragraph("one\n\ntwo", 5, image);
        assert_eq!(text, format!("one\n\n{image}\n\ntwo"));
        assert_eq!(&text[next..], "two");
        let (text, next) = as_paragraph("one\ntwo", 4, image);
        assert_eq!(text, format!("one\n\n{image}\n\ntwo"));
        assert_eq!(&text[next..], "two");
    }

    /// Files attached one after another are paragraphs of their own, each
    /// drawn as its card, not links run together in one line.
    #[test]
    fn files_attached_in_a_row_are_separate_paragraphs() {
        let (first, second) = (
            "[a.txt](./attachments/a.txt)",
            "[b.pdf](./attachments/b.pdf)",
        );
        let (text, next) = as_paragraph("Notes", 5, first);
        let (text, _) = as_paragraph(&text, next, second);
        assert_eq!(text, format!("Notes\n\n{first}\n\n{second}\n"));
    }
}
