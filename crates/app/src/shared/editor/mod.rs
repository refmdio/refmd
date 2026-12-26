//! The Markdown source editor of one document: local edits are saved after a
//! short pause in typing, and changes from others are merged into the text
//! without moving the caret, waiting while an input method composes. Where
//! this device may not change the document, as for a viewer or a device with
//! limited access, the title and text are read only, with a notice.

pub mod comments;
pub mod comments_host;
pub mod comments_view;
pub mod doclinks;
pub mod export_context;
pub mod link_preview;
pub mod links;
pub mod nvim;
pub mod nvim_config_view;
pub mod preview;
pub mod properties;
pub mod publish;
pub mod rendered;
pub mod rendered_markdown;
pub mod suggestions;
pub mod tags;
pub mod text;
pub mod text_input;

#[cfg(all(test, not(target_arch = "wasm32")))]
mod editing_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod parser_fuzz_tests;

mod attachments;
mod marks;
mod nvim_adapter;
mod render;
mod sync;

use std::rc::Rc;
use std::time::Duration;

use futures::FutureExt as _;
use gpui_kit::component::input::{
    EditorState, InputEvent, InputState, Position, TextDecorationCollection,
};
use gpui_kit::*;

use super::backend::Backend;
use super::lists::Key as ListKey;
use super::model::ItemId;
use super::text::line_and_column;
use crate::i18n::tr;

pub(crate) use attachments::clipboard_attachments_from;
pub use render::{read_only_notice, title_field};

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
    suppressed_body_changes: usize,
    synced_title: String,
    /// Monotonic counter incremented on local title edits/renames so stale
    /// `sync_title` replies cannot overwrite a newer title.
    title_gen: u64,
    save: Option<Task<()>>,
    /// Number of `set_text` calls currently executing in the backend; typing
    /// edits coalesce into `save_dirty` until in-flight writes finish and
    /// cooldown expires, while explicit `save_now` calls enqueue immediately.
    save_in_flight_count: usize,
    save_seq: u64,
    applied_save_seq: u64,
    in_flight_text: Option<String>,
    save_dirty: bool,
    /// A change from others arrived while text was being composed or an async
    /// `set_text` was in flight.
    remote_waiting: bool,
    remote_drain_scheduled: bool,
    window_handle: AnyWindowHandle,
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
    /// Whether this editor holds a device-local temporary note (never persisted
    /// to CRDT/backend documents).
    scratch: bool,
    /// Whether line numbers are shown (only in split view, hidden in single
    /// source view).
    show_line_numbers: bool,
    applied_line_numbers: bool,
    /// Lazily set on the first `DocumentEditor::render` so the backing `body`
    /// `EditorState` does not run whole-document `syntect` Markdown parses on
    /// every edit while `RenderedEditor` owns the visible view (which on Web
    /// `wasm32` blocked the single-threaded main loop for ~300 ms 150 ms after
    /// typing pauses).
    highlighter_attached: bool,
    /// The plugins' commands of the editor's menu.
    menu_commands: Option<MenuCommands>,
    /// Plugin `editor.paste` interceptor for the plain Markdown editor.
    paste_handler: Option<PasteHandler>,
    /// Encapsulated embedded Neovim modal-editing state for this document.
    nvim: nvim_adapter::NvimEditorState,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl<B: Backend> EventEmitter<EditorEvent> for DocumentEditor<B> {}

impl<B: Backend> Focusable for DocumentEditor<B> {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl<B: Backend> DocumentEditor<B> {
    /// Offers plugins' commands in the editor's menu.
    pub fn set_menu_commands(&mut self, commands: MenuCommands) {
        self.menu_commands = Some(commands);
    }

    /// Sets the plugin `editor.paste` interceptor for the plain Markdown editor.
    pub fn set_paste_handler(&mut self, handler: PasteHandler) {
        self.paste_handler = Some(handler);
    }

    #[cfg(test)]
    pub fn new(
        backend: Rc<B>,
        workspace: ItemId,
        resource: ItemId,
        title: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_with_title_state(backend, workspace, resource, title, false, window, cx)
    }

    /// Creates an editor for `resource`. When `title_known` is `true` (because
    /// the caller already read `title` from the loaded workspace document list),
    /// skips firing a redundant `backend.documents(workspace)` RPC for title sync.
    pub fn new_with_title_state(
        backend: Rc<B>,
        workspace: ItemId,
        resource: ItemId,
        title: &str,
        title_known: bool,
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
        let mut editor = Self::build(
            backend,
            workspace,
            resource,
            title.to_owned(),
            text,
            pending,
            false,
            window,
            cx,
        );
        // The title the editor opened with may be older than the document's,
        // as for a tab restored when the window opens before `this.documents`
        // has loaded.
        if !title_known {
            editor.sync_title(window, cx);
        }
        editor
    }

    /// Creates an editor for a device-local temporary note that never reads or
    /// writes workspace documents in the backend.
    pub fn new_scratch(
        backend: Rc<B>,
        id: ItemId,
        title: &str,
        body: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::build(
            backend,
            super::scratch::SCRATCH_WORKSPACE,
            id,
            title.to_owned(),
            body.to_owned(),
            false,
            true,
            window,
            cx,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn build(
        backend: Rc<B>,
        workspace: ItemId,
        resource: ItemId,
        title_value: String,
        text: String,
        pending: bool,
        scratch: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let placeholder = if scratch {
            tr("scratch.title")
        } else {
            tr("common.untitled")
        };
        let title = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(placeholder)
                .default_value(title_value.clone())
        });
        let body_value = text.clone();
        let body = cx.new(|cx| {
            // Plain Markdown, with line numbers, highlighted as Markdown once
            // `DocumentEditor` is actually rendered; typed brackets stay as
            // typed, as in prose.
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
                    if this.suppressed_body_changes > 0 {
                        this.suppressed_body_changes -= 1;
                        this.last_body_len = this.body.read(cx).text().len();
                        return;
                    }
                    let prev_len = this.last_body_len;
                    let new_len = this.body.read(cx).text().len();
                    this.last_body_len = new_len;
                    if new_len == prev_len + 1
                        && this.editable
                        && this.body.focus_handle(cx).is_focused(window)
                        && !this.body.read(cx).is_composing()
                        && !this.nvim_is_non_insert()
                    {
                        let (cursor, maybe_fence_char) = {
                            let state = this.body.read(cx);
                            let c = state.cursor();
                            let ch = (c > 0 && c <= state.text().len())
                                .then(|| state.text().byte(c - 1));
                            (c, ch)
                        };
                        if matches!(maybe_fence_char, Some(b'`' | b'~')) {
                            let current = this.body.read(cx).value().to_string();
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
        Self {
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
            suppressed_body_changes: 0,
            synced_text: text,
            synced_title: title_value,
            title_gen: 0,
            save: None,
            save_in_flight_count: 0,
            save_seq: 0,
            applied_save_seq: 0,
            in_flight_text: None,
            save_dirty: false,
            remote_waiting: false,
            remote_drain_scheduled: false,
            window_handle: window.window_handle(),
            caret_after_merge: None,
            pending,
            focus_title_on_load: false,
            editable: true,
            scratch,
            show_line_numbers: false,
            applied_line_numbers: false,
            highlighter_attached: false,
            menu_commands: None,
            paste_handler: None,
            nvim: nvim_adapter::NvimEditorState::default(),
            language: None,
            focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        }
    }

    /// Whether this editor holds a device-local temporary note.
    pub fn is_scratch(&self) -> bool {
        self.scratch
    }

    /// Mirrors a title edited in another pane of the same temporary note.
    pub fn sync_scratch_title(
        &mut self,
        title: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.scratch
            && title != self.synced_title
            && !self.title.focus_handle(cx).is_focused(window)
        {
            self.title
                .update(cx, |input, cx| input.set_value(title.clone(), window, cx));
            self.synced_title = title;
            cx.notify();
        }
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
        self.nvim.relative_line_numbers
    }

    /// Enables or disables relative line numbers in rendered editing.
    pub fn set_relative_line_numbers(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.nvim.relative_line_numbers != enabled {
            self.nvim.relative_line_numbers = enabled;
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
            if self.nvim.was_focused {
                self.sync_nvim_buffer(cx);
            }
            self.update_nvim_marks(cx);
            cx.notify();
        }
        if !self.pending && std::mem::take(&mut self.focus_title_on_load) {
            self.title.update(cx, |title, cx| title.focus(window, cx));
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
        self.body.read(cx).text().len()
    }

    /// Whether `self.body` currently holds `expected` without materializing an
    /// owned `String` from the underlying `Rope`.
    pub(crate) fn body_matches(&self, expected: &str, cx: &App) -> bool {
        rope_matches(self.body.read(cx).text(), expected)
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
        if !self.editable || self.body_matches(&text, cx) {
            return;
        }
        self.last_body_len = text.len();
        self.body
            .update(cx, |body, cx| body.set_value(text, window, cx));
        self.schedule_save(cx);
        if self.remote_waiting && !self.body.read(cx).is_composing() {
            self.refresh(window, cx);
        }
    }

    /// Applies a targeted UTF-8 byte-range replacement in `self.body` without
    /// rebuilding the entire rope, soft-wrap display map, or syntax highlighter,
    /// falling back to `set_value(full_text)` if `self.body` is composing or
    /// out of sync.
    pub(crate) fn replace_range(
        &mut self,
        range: std::ops::Range<usize>,
        replacement: &str,
        full_text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.editable || self.body_matches(full_text, cx) {
            return;
        }
        let can_incremental = {
            let body = self.body.read(cx);
            let rope = body.text();
            !body.is_composing()
                && range.start <= range.end
                && range.end <= rope.len()
                && rope.len() - range.len() + replacement.len() == full_text.len()
                && rope.is_char_boundary(range.start)
                && rope.is_char_boundary(range.end)
        };
        if can_incremental {
            let repl = SharedString::from(replacement.to_owned());
            // `EditorState::replace` emits one `InputEvent::Change`, which GPUI
            // delivers after any outer `Entity<DocumentEditor>::update` finishes;
            // consume it via counter so it never triggers a duplicate `schedule_save`.
            self.suppressed_body_changes += 1;
            self.body.update(cx, |body, cx| {
                body.set_selected_range(range, cx);
                body.replace(repl, window, cx);
            });
            if !self.body_matches(full_text, cx) {
                let full_owned = full_text.to_owned();
                self.body
                    .update(cx, |body, cx| body.set_value(full_owned, window, cx));
            }
        } else {
            let full_owned = full_text.to_owned();
            self.body
                .update(cx, |body, cx| body.set_value(full_owned, window, cx));
        }
        self.last_body_len = full_text.len();
        self.schedule_save(cx);
        if self.remote_waiting && !self.body.read(cx).is_composing() {
            self.refresh(window, cx);
        }
    }

    #[cfg(feature = "perf-harness")]
    pub fn is_save_in_flight(&self) -> bool {
        self.save_in_flight_count > 0 || self.save_dirty
    }

    #[cfg(feature = "perf-harness")]
    pub fn is_save_cooldown_active(&self) -> bool {
        self.save.is_some()
    }

    #[cfg(any(test, feature = "perf-harness"))]
    pub fn synced_text_len(&self) -> usize {
        self.synced_text.len()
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

    /// Words its placeholders in the interface's language, once it changed.
    pub fn follow_language(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let language = crate::i18n::current();
        if self.language != Some(language) {
            self.language = Some(language);
            self.title.update(cx, |title, cx| {
                let placeholder = if self.scratch {
                    tr("scratch.title")
                } else {
                    tr("common.untitled")
                };
                title.set_placeholder(placeholder, window, cx)
            });
        }
    }
}

fn position(text: &str, offset: usize) -> Position {
    let (line, column) = line_and_column(text, offset);
    Position::new(line, column)
}

/// Zero-allocation comparison between a [`gpui_kit::component::input::Rope`]
/// and an expected UTF-8 `&str`.
pub(crate) fn rope_matches(rope: &gpui_kit::component::input::Rope, expected: &str) -> bool {
    if rope.len() != expected.len() {
        return false;
    }
    let mut offset = 0usize;
    for chunk in rope.chunks() {
        let end = offset + chunk.len();
        if expected.as_bytes().get(offset..end) != Some(chunk.as_bytes()) {
            return false;
        }
        offset = end;
    }
    offset == expected.len()
}
