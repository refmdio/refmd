//! Neovim (`nvim-wasm`) integration layer: MessagePack-RPC framing,
//! shared editor bridge state, and workbench action mapping.

pub mod display_motion;
pub mod msgpack;
pub mod protocol;

use msgpack::Value;
use protocol::RpcMessage;

/// High-level Neovim mode reported in the status bar and editor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NvimMode {
    #[default]
    Normal,
    Insert,
    Visual,
    VisualLine,
    VisualBlock,
    Replace,
    Command,
    OperatorPending,
}

impl NvimMode {
    pub fn from_nvim_code(code: &str) -> Self {
        match code {
            "i" | "ic" | "ix" => Self::Insert,
            "v" | "vs" => Self::Visual,
            "V" | "Vs" => Self::VisualLine,
            "\x16" | "\x16s" => Self::VisualBlock,
            "R" | "Rc" | "Rx" | "Rv" | "Rvc" | "Rvx" => Self::Replace,
            "c" | "cv" | "ce" | "r" | "rm" | "r?" | "!" => Self::Command,
            "no" | "nov" | "noV" | "no\x16" => Self::OperatorPending,
            _ => Self::Normal,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Normal => "NORMAL",
            Self::Insert => "INSERT",
            Self::Visual => "VISUAL",
            Self::VisualLine => "V-LINE",
            Self::VisualBlock => "V-BLOCK",
            Self::Replace => "REPLACE",
            Self::Command => "COMMAND",
            Self::OperatorPending => "NORMAL",
        }
    }

    /// Highlight style for the Neovim block/replace cursor in both source and
    /// rendered editors.
    pub fn cursor_highlight(self, cx: &gpui_kit::App) -> gpui_kit::HighlightStyle {
        use gpui_kit::component::ActiveTheme as _;
        let primary = cx.theme().primary;
        if matches!(self, Self::Replace) {
            gpui_kit::HighlightStyle {
                background_color: Some(primary.opacity(0.28)),
                underline: Some(gpui_kit::UnderlineStyle {
                    thickness: gpui_kit::px(2.),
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
        }
    }
}

/// Active command-line state (`:`, `/`, `?`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NvimCmdline {
    pub visible: bool,
    pub prompt: String,
    pub content: String,
    pub pos: usize,
}

/// Visual selection coordinates (0-based line and byte column).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NvimSelection {
    pub anchor_line: usize,
    pub anchor_col: usize,
    pub head_line: usize,
    pub head_col: usize,
}

/// Snapshot of Neovim UI state mirrored into RefMD.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NvimState {
    pub mode: NvimMode,
    pub line: usize,
    pub col: usize,
    pub selection: Option<NvimSelection>,
    /// Active `hlsearch` / `incsearch` matches as `(0-based line, start_byte, end_byte)`.
    pub search_matches: Vec<(usize, usize, usize)>,
    pub cmdline: NvimCmdline,
    pub message: Option<String>,
    pub showcmd: String,
}

/// Workbench-level action requested by Neovim (`:w`, `<C-w>v`, `<leader>ff`, etc.).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NvimWorkbenchAction {
    Save,
    SaveAndClose,
    Vsplit,
    Hsplit,
    ClosePane,
    NextPane,
    FocusLeft,
    FocusRight,
    FocusUp,
    FocusDown,
    NextTab,
    PrevTab,
    QuickOpen,
    SearchAll,
    ToggleSidebar,
}

impl NvimWorkbenchAction {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "save" => Some(Self::Save),
            "save_and_close" => Some(Self::SaveAndClose),
            "vsplit" => Some(Self::Vsplit),
            "hsplit" => Some(Self::Hsplit),
            "close_pane" => Some(Self::ClosePane),
            "next_pane" => Some(Self::NextPane),
            "focus_left" => Some(Self::FocusLeft),
            "focus_right" => Some(Self::FocusRight),
            "focus_up" => Some(Self::FocusUp),
            "focus_down" => Some(Self::FocusDown),
            "next_tab" => Some(Self::NextTab),
            "prev_tab" => Some(Self::PrevTab),
            "quick_open" => Some(Self::QuickOpen),
            "search_all" => Some(Self::SearchAll),
            "toggle_sidebar" => Some(Self::ToggleSidebar),
            _ => None,
        }
    }
}

/// Editor-local action requested by Neovim (`zz`/`zt`/`zb`, `<C-e>`/`<C-y>`,
/// `za`/`zo`/`zc`/`zR`/`zM`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NvimEditorAction {
    ScrollCenter,
    ScrollTop,
    ScrollBottom,
    ScrollDownLines(usize),
    ScrollUpLines(usize),
    FoldToggle,
    FoldOpen,
    FoldClose,
    FoldOpenAll,
    FoldCloseAll,
}

impl NvimEditorAction {
    pub fn from_name(name: &str, count: usize) -> Option<Self> {
        let count = count.max(1);
        match name {
            "scroll_center" => Some(Self::ScrollCenter),
            "scroll_top" => Some(Self::ScrollTop),
            "scroll_bottom" => Some(Self::ScrollBottom),
            "scroll_down_lines" => Some(Self::ScrollDownLines(count)),
            "scroll_up_lines" => Some(Self::ScrollUpLines(count)),
            "fold_toggle" => Some(Self::FoldToggle),
            "fold_open" => Some(Self::FoldOpen),
            "fold_close" => Some(Self::FoldClose),
            "fold_open_all" => Some(Self::FoldOpenAll),
            "fold_close_all" => Some(Self::FoldCloseAll),
            _ => None,
        }
    }
}

/// Visual/display-line motion requested by Neovim (`gj`, `gk`, `g0`, `g^`, `g$`,
/// `gm`, `H`, `M`, `L`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayMotion {
    Down,
    Up,
    Home,
    FirstNonBlank,
    End,
    Middle,
    ViewportTop,
    ViewportMiddle,
    ViewportBottom,
}

impl DisplayMotion {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "down" => Some(Self::Down),
            "up" => Some(Self::Up),
            "home" => Some(Self::Home),
            "first_non_blank" => Some(Self::FirstNonBlank),
            "end" => Some(Self::End),
            "middle" => Some(Self::Middle),
            "viewport_top" => Some(Self::ViewportTop),
            "viewport_middle" => Some(Self::ViewportMiddle),
            "viewport_bottom" => Some(Self::ViewportBottom),
            _ => None,
        }
    }
}

/// Synchronous RPC request from Neovim asking RefMD for the target
/// `(0-based line, 0-based UTF-8 byte column)` of a wrapped display-line motion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisplayMotionRequest {
    pub msgid: u64,
    pub motion: DisplayMotion,
    pub count: usize,
    pub mode: NvimMode,
    pub line: usize,
    pub col: usize,
}

/// Events produced by the Neovim bridge for the RefMD editor/workbench.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NvimEvent {
    Ready,
    StateChanged(NvimState),
    BufferTextChanged(String),
    WorkbenchAction(NvimWorkbenchAction),
    EditorAction(NvimEditorAction),
    ClipboardWrite(String),
    DisplayMotionRequest(DisplayMotionRequest),
    Error(String),
}

/// A Pure Lua plugin package loaded into Neovim's `package.preload` table.
/// May hold a single user-written module or multiple modules imported from a
/// third-party plugin ZIP archive.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct NvimPlugin {
    /// Display / package name (e.g. `"Comment.nvim"` or `"my_plugin"`).
    pub name: String,
    /// Primary Lua module name for `require("<module>")`.
    pub module: String,
    /// All `(lua_module_name, lua_source)` pairs registered in `package.preload`.
    pub modules: Vec<(String, String)>,
}

impl NvimPlugin {
    /// Creates a single-module Pure Lua plugin.
    pub fn single(name: String, code: String) -> Self {
        Self {
            module: name.clone(),
            modules: vec![(name.clone(), code)],
            name,
        }
    }

    /// Returns the single module's source code if this is a 1-file plugin.
    pub fn single_code(&self) -> Option<&str> {
        if self.modules.len() == 1 {
            Some(self.modules[0].1.as_str())
        } else {
            None
        }
    }

    /// Extracts a Pure Lua plugin package from a ZIP archive (such as a GitHub
    /// repository "Download ZIP" archive).
    ///
    /// Scans `lua/**/*.lua` (stripping any single top-level wrapper folder) and
    /// maps `lua/foo/init.lua` -> `"foo"`, `lua/foo/bar.lua` -> `"foo.bar"`.
    /// Falls back to top-level `*.lua` files when no `lua/` directory exists.
    pub fn from_zip(file_name: &str, bytes: &[u8]) -> Result<Self, String> {
        let files = read_zip_lua_files(bytes)
            .map_err(|_| "Could not read ZIP archive.".to_owned())?;
        if files.is_empty() {
            return Err("No .lua files found in ZIP archive.".to_owned());
        }

        // Strip a common single top-level directory (e.g. `Comment.nvim-master/`).
        let common_prefix = files
            .first()
            .and_then(|(p, _)| p.split_once('/').map(|(head, _)| format!("{head}/")))
            .filter(|prefix| files.iter().all(|(p, _)| p.starts_with(prefix.as_str())));

        let stripped: Vec<(&str, &str)> = files
            .iter()
            .map(|(p, code)| {
                let rel = common_prefix
                    .as_deref()
                    .and_then(|pre| p.strip_prefix(pre))
                    .unwrap_or(p.as_str());
                (rel, code.as_str())
            })
            .collect();

        let mut modules: Vec<(String, String)> = Vec::new();
        for &(rel, code) in &stripped {
            if let Some(under_lua) = rel.strip_prefix("lua/")
                && let Some(mod_name) = lua_path_to_module(under_lua)
            {
                modules.push((mod_name, code.to_owned()));
            }
        }
        if modules.is_empty() {
            for &(rel, code) in &stripped {
                if !rel.contains('/')
                    && let Some(mod_name) = lua_path_to_module(rel)
                {
                    modules.push((mod_name, code.to_owned()));
                }
            }
        }
        if modules.is_empty() {
            return Err("No Lua modules found under lua/ in ZIP archive.".to_owned());
        }
        modules.sort_by(|a, b| a.0.cmp(&b.0));
        modules.dedup_by(|a, b| a.0 == b.0);

        let primary = modules
            .iter()
            .min_by_key(|(m, _)| (m.matches('.').count(), m.len()))
            .map(|(m, _)| m.clone())
            .unwrap_or_default();

        let clean_name = file_name
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(file_name)
            .strip_suffix(".zip")
            .unwrap_or(file_name);
        let clean_name = clean_name
            .strip_suffix("-main")
            .or_else(|| clean_name.strip_suffix("-master"))
            .unwrap_or(clean_name)
            .trim();
        let name = if clean_name.is_empty() {
            primary.clone()
        } else {
            clean_name.to_owned()
        };

        Ok(Self {
            name,
            module: primary,
            modules,
        })
    }
}

/// Reads `.lua` text files from a ZIP archive (e.g. a GitHub repository ZIP
/// of a Pure Lua Neovim plugin), skipping non-Lua entries.
fn read_zip_lua_files(bytes: &[u8]) -> Result<Vec<(String, String)>, super::zip::ZipError> {
    const MAX_LUA_ZIP_BYTES: usize = 20 * 1024 * 1024;
    const MAX_LUA_ZIP_ENTRIES: usize = 2048;
    const MAX_LUA_FILE_BYTES: u64 = 1024 * 1024;
    const MAX_LUA_TOTAL: usize = 4 * 1024 * 1024;
    if bytes.len() > MAX_LUA_ZIP_BYTES {
        return Err(super::zip::ZipError::TooLarge);
    }
    let entries = super::zip::entries_up_to(bytes, MAX_LUA_ZIP_ENTRIES)?;
    let mut out = Vec::new();
    let mut total = 0usize;
    for entry in &entries {
        if entry.name.ends_with('/') || !entry.name.ends_with(".lua") {
            continue;
        }
        if entry.size > MAX_LUA_FILE_BYTES {
            return Err(super::zip::ZipError::TooLarge);
        }
        let data = super::zip::read(bytes, entry)?;
        total = total.saturating_add(data.len());
        if total > MAX_LUA_TOTAL {
            return Err(super::zip::ZipError::TooLarge);
        }
        let text = String::from_utf8(data).map_err(|_| super::zip::ZipError::Unreadable)?;
        out.push((entry.name.clone(), text));
    }
    Ok(out)
}

fn lua_path_to_module(rel: &str) -> Option<String> {
    let stem = rel.strip_suffix(".lua")?;
    let stem = stem.strip_suffix("/init").unwrap_or(stem);
    if stem.is_empty() || stem.starts_with('.') {
        return None;
    }
    Some(stem.replace('/', "."))
}

/// User configuration passed when starting the Neovim WASI runtime.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NvimConfig {
    /// User's `init.lua` executed after RefMD's bootstrap Lua.
    pub init_lua: String,
    /// Pure Lua plugins registered in `package.preload` before `init.lua` runs.
    pub plugins: Vec<NvimPlugin>,
}

impl NvimConfig {
    /// Whether no custom `init.lua` or Pure Lua plugins are configured.
    pub fn is_empty(&self) -> bool {
        self.init_lua.trim().is_empty() && self.plugins.is_empty()
    }

    /// Flattens all plugin modules into `(module_name, lua_source)` pairs.
    pub fn flattened_modules(&self) -> Vec<(String, String)> {
        self.plugins
            .iter()
            .flat_map(|p| p.modules.iter().cloned())
            .collect()
    }
}

/// Platform-neutral handle to a running Neovim WASI instance (Wasmtime on
/// desktop, dedicated SAB Web Worker on web).
pub trait NvimRuntime {
    /// Returns true once Neovim has finished its initial RPC bootstrap.
    fn is_ready(&self) -> bool;
    /// Sends raw keys in Neovim `nvim_input` notation.
    fn send_input(&self, keys: &str);
    /// Synchronizes RefMD document text into Neovim using minimal line diffs.
    fn sync_text(&self, text: &str, cursor: Option<(usize, usize)>);
    /// Switches Neovim to the per-document buffer for `doc_key` (preserving
    /// each document's undo tree, marks, and jumplist) and applies minimal line
    /// diffs only if `text` changed externally.
    fn switch_document(&self, _doc_key: &str, text: &str, cursor: Option<(usize, usize)>) {
        self.sync_text(text, cursor);
    }

    /// Atomically synchronizes RefMD document text into Neovim and queues
    /// `keys` strictly after the buffer diff finishes inside the same Lua RPC.
    fn sync_text_and_input(&self, text: &str, cursor: Option<(usize, usize)>, keys: &str) {
        self.sync_text(text, cursor);
        self.send_input(keys);
    }
    /// Moves Neovim's cursor to `(0-based line, 0-based UTF-8 byte column)`.
    fn set_cursor(&self, line: usize, col: usize);
    /// Syncs the host system clipboard into Neovim's unnamed, `+`, and `*`
    /// registers, optionally executing `keys` right after `setreg` completes.
    fn set_clipboard(&self, text: &str, keys: Option<&str>);
    /// Replies to a synchronous [`NvimEvent::DisplayMotionRequest`] with the
    /// target `(0-based line, 0-based UTF-8 byte column)`, or `None` to fall
    /// back to Neovim's built-in display motion.
    fn respond_display_motion(&self, _msgid: u64, _target: Option<(usize, usize)>) {}
    /// Updates Neovim's UI viewport `(cols, rows)` and whether the host editor
    /// resolves wrapped display-line motions (`gj`, `gk`, `g0`, `g^`, `g$`, `gm`).
    fn set_viewport(&self, _cols: u64, _rows: u64, _has_display_lines: bool) {}
    /// Drains all pending events without blocking.
    fn drain_events(&self) -> Vec<NvimEvent>;
    /// Returns a channel signaled immediately whenever new events arrive so
    /// editors can react without polling timers.
    fn subscribe_wake(&self) -> futures::channel::mpsc::UnboundedReceiver<()>;
}

/// Pure stateful bridge between Neovim's MessagePack-RPC notifications and
/// RefMD's document text and UI state.
///
/// Echo suppression uses Neovim's `changedtick` reported by
/// `_G.__refmd_apply_diff` (and its RPC response), never a fragile event
/// counter. Split `nvim_buf_lines_event` chunks (`more == true`) are buffered
/// until the final chunk arrives.
#[derive(Default)]
pub struct NvimBridge {
    lines: Vec<String>,
    /// Per-document line snapshots keyed by document ID so switching tabs
    /// preserves each buffer's undo history, marks, and jumplist in Neovim.
    doc_lines: std::collections::BTreeMap<String, Vec<String>>,
    active_doc: Option<String>,
    state: NvimState,
    /// `changedtick` values generated by our own `_G.__refmd_apply_diff`
    /// pushes; matching `nvim_buf_lines_event` notifications are not echoed
    /// back into CRDT.
    ignored_ticks: std::collections::BTreeSet<u64>,
    /// RPC request IDs of in-flight `_G.__refmd_apply_diff` calls.
    pending_sync_requests: std::collections::BTreeSet<u64>,
    /// True while a multi-chunk `nvim_buf_lines_event` (`more == true`) is in
    /// progress and has at least one non-ignored edit.
    pending_emit: bool,
    /// Last viewport `(cols, rows, has_display_lines)` pushed to Neovim, for
    /// deduplicating resize/capability RPCs.
    last_viewport: Option<(u64, u64, bool)>,
    next_msgid: u64,
}

impl NvimBridge {
    pub fn new() -> Self {
        Self {
            lines: vec![String::new()],
            doc_lines: std::collections::BTreeMap::new(),
            active_doc: None,
            state: NvimState::default(),
            ignored_ticks: std::collections::BTreeSet::new(),
            pending_sync_requests: std::collections::BTreeSet::new(),
            pending_emit: false,
            last_viewport: None,
            next_msgid: 1,
        }
    }

    pub fn next_id(&mut self) -> u64 {
        let id = self.next_msgid;
        self.next_msgid += 1;
        id
    }

    #[cfg(test)]
    pub fn state(&self) -> &NvimState {
        &self.state
    }

    pub fn text(&self) -> String {
        self.lines.join("\n")
    }

    /// Computes the minimal line-range diff between the current buffer and
    /// `text`, returning an RPC frame to apply only the changed lines in
    /// Neovim so cursor position and undo history stay intact.
    pub fn push_document_text(
        &mut self,
        text: &str,
        cursor: Option<(usize, usize)>,
    ) -> Option<Vec<u8>> {
        self.push_document_text_with_input(text, cursor, None)
    }

    pub fn push_document_text_with_input(
        &mut self,
        text: &str,
        cursor: Option<(usize, usize)>,
        after_input: Option<&str>,
    ) -> Option<Vec<u8>> {
        let new_lines: Vec<String> = if text.is_empty() {
            vec![String::new()]
        } else {
            text.split('\n').map(str::to_owned).collect()
        };
        if new_lines == self.lines {
            if let Some(keys) = after_input {
                let mut frame = Vec::new();
                if let Some((line, col)) = cursor
                    && (line, col) != (self.state.line, self.state.col)
                {
                    frame.extend_from_slice(&self.push_cursor(line, col));
                }
                frame.extend_from_slice(&protocol::encode_input(keys));
                return Some(frame);
            }
            return cursor
                .filter(|&(line, col)| (line, col) != (self.state.line, self.state.col))
                .map(|(line, col)| self.push_cursor(line, col));
        }
        let mut prefix = 0usize;
        let min_len = self.lines.len().min(new_lines.len());
        while prefix < min_len && self.lines[prefix] == new_lines[prefix] {
            prefix += 1;
        }
        let mut old_end = self.lines.len();
        let mut new_end = new_lines.len();
        while old_end > prefix
            && new_end > prefix
            && self.lines[old_end - 1] == new_lines[new_end - 1]
        {
            old_end -= 1;
            new_end -= 1;
        }
        let replacement = &new_lines[prefix..new_end];
        let id = self.next_id();
        self.pending_sync_requests.insert(id);
        let frame = protocol::encode_apply_diff_with_input(
            id,
            prefix,
            old_end,
            replacement,
            cursor,
            after_input,
        );
        self.lines = new_lines;
        if let Some(doc) = &self.active_doc {
            self.doc_lines.insert(doc.clone(), self.lines.clone());
        }
        Some(frame)
    }

    /// Switches Neovim to the per-document buffer for `doc_key`, applying a
    /// minimal line diff only if `text` differs from the buffer's last known
    /// content. When returning to an unchanged buffer, Neovim preserves its
    /// undo tree, marks, jumplist, and cursor position intact.
    pub fn push_switch_document(
        &mut self,
        doc_key: &str,
        text: &str,
        cursor: Option<(usize, usize)>,
    ) -> Option<Vec<u8>> {
        let new_lines: Vec<String> = if text.is_empty() {
            vec![String::new()]
        } else {
            text.split('\n').map(str::to_owned).collect()
        };
        if self.active_doc.as_deref() == Some(doc_key) {
            return self.push_document_text(text, cursor);
        }
        let existed = self.doc_lines.contains_key(doc_key);
        let prev_lines = self
            .doc_lines
            .get(doc_key)
            .cloned()
            .unwrap_or_else(|| vec![String::new()]);
        let id = self.next_id();
        self.pending_sync_requests.insert(id);
        let frame = if existed && prev_lines == new_lines {
            // Buffer already exists with identical content: switch without
            // mutating text or overwriting Neovim's saved cursor/marks/undo.
            protocol::encode_switch_buffer(id, doc_key, None, None)
        } else {
            let mut prefix = 0usize;
            let min_len = prev_lines.len().min(new_lines.len());
            while prefix < min_len && prev_lines[prefix] == new_lines[prefix] {
                prefix += 1;
            }
            let mut old_end = prev_lines.len();
            let mut new_end = new_lines.len();
            while old_end > prefix
                && new_end > prefix
                && prev_lines[old_end - 1] == new_lines[new_end - 1]
            {
                old_end -= 1;
                new_end -= 1;
            }
            let replacement = &new_lines[prefix..new_end];
            protocol::encode_switch_buffer(
                id,
                doc_key,
                Some((prefix, old_end, replacement)),
                cursor,
            )
        };
        self.active_doc = Some(doc_key.to_owned());
        self.lines = new_lines.clone();
        self.doc_lines.insert(doc_key.to_owned(), new_lines);
        Some(frame)
    }

    /// Encodes a cursor move request for Neovim.
    pub fn push_cursor(&mut self, line: usize, col: usize) -> Vec<u8> {
        let id = self.next_id();
        protocol::encode_set_cursor(id, line, col)
    }

    /// Encodes a system clipboard sync (`_G.__refmd_set_clipboard`).
    pub fn push_clipboard(&mut self, text: &str, keys: Option<&str>) -> Vec<u8> {
        let id = self.next_id();
        protocol::encode_set_clipboard(id, text, keys)
    }

    /// Encodes `nvim_ui_try_resize` and `_G.__refmd_set_display_lines` when
    /// the editor viewport or display-line support changed.
    pub fn push_viewport(
        &mut self,
        cols: u64,
        rows: u64,
        has_display_lines: bool,
    ) -> Option<Vec<u8>> {
        let cols = cols.clamp(20, 400);
        let rows = rows.clamp(5, 200);
        let next = (cols, rows, has_display_lines);
        if self.last_viewport == Some(next) {
            return None;
        }
        let mut frame = Vec::new();
        let prev = self.last_viewport;
        if prev.is_none_or(|(c, r, _)| c != cols || r != rows) {
            let id = self.next_id();
            frame.extend_from_slice(&protocol::encode_ui_try_resize(id, cols, rows));
        }
        if prev.is_none_or(|(_, _, d)| d != has_display_lines) {
            let id = self.next_id();
            frame.extend_from_slice(&protocol::encode_set_display_lines(id, has_display_lines));
        }
        self.last_viewport = Some(next);
        (!frame.is_empty()).then_some(frame)
    }

    /// Encodes the RPC response to a [`DisplayMotionRequest`].
    pub fn encode_display_motion_response(msgid: u64, target: Option<(usize, usize)>) -> Vec<u8> {
        let result = match target {
            Some((line, col)) => {
                Value::Array(vec![Value::Uint(line as u64), Value::Uint(col as u64)])
            }
            None => Value::Nil,
        };
        protocol::encode_response(msgid, Value::Nil, result)
    }

    /// Handles one decoded RPC message from Neovim and returns any UI events.
    pub fn handle_rpc(&mut self, msg: RpcMessage) -> Vec<NvimEvent> {
        let mut events = Vec::new();
        match msg {
            RpcMessage::Response {
                msgid,
                error,
                result,
            } => {
                let was_sync = self.pending_sync_requests.remove(&msgid);
                if error != Value::Nil {
                    events.push(NvimEvent::Error(format!(
                        "rpc error (id={msgid}): {error:?}"
                    )));
                } else if was_sync && let Some(tick) = result.as_u64() {
                    self.ignored_ticks.insert(tick);
                }
                return events;
            }
            RpcMessage::Request {
                msgid,
                method,
                params,
            } => {
                if method == "refmd_display_motion"
                    && let Some(map) = params.first()
                    && let Some(motion_name) = map.get("motion").and_then(Value::as_str)
                    && let Some(motion) = DisplayMotion::from_name(motion_name)
                {
                    let count =
                        map.get("count").and_then(Value::as_u64).unwrap_or(1).max(1) as usize;
                    let mode = map
                        .get("mode")
                        .and_then(Value::as_str)
                        .map(NvimMode::from_nvim_code)
                        .unwrap_or(self.state.mode);
                    let line = map
                        .get("line")
                        .and_then(Value::as_u64)
                        .map_or(self.state.line, |v| v as usize);
                    let col = map
                        .get("col")
                        .and_then(Value::as_u64)
                        .map_or(self.state.col, |v| v as usize);
                    events.push(NvimEvent::DisplayMotionRequest(DisplayMotionRequest {
                        msgid,
                        motion,
                        count,
                        mode,
                        line,
                        col,
                    }));
                }
                return events;
            }
            RpcMessage::Notification { method, params } => match method.as_str() {
                "refmd_lines" => {
                    // [firstline, lastline, linedata] emitted only for genuine
                    // Neovim edits (host-initiated apply_diff calls are
                    // suppressed synchronously inside Lua).
                    if let Some(payload) = params.first().and_then(Value::as_array)
                        && payload.len() >= 3
                        && let (Some(first), Some(last), Some(linedata)) = (
                            payload[0].as_i64(),
                            payload[1].as_i64(),
                            payload[2].as_array(),
                        )
                    {
                        let replacement: Vec<String> = linedata
                            .iter()
                            .map(|v| v.as_str().unwrap_or_default().to_owned())
                            .collect();
                        let start = (first.max(0) as usize).min(self.lines.len());
                        let end = if last < 0 {
                            self.lines.len()
                        } else {
                            (last as usize).min(self.lines.len())
                        };
                        let end = end.max(start);
                        self.lines.splice(start..end, replacement);
                        if let Some(doc) = &self.active_doc {
                            self.doc_lines.insert(doc.clone(), self.lines.clone());
                        }
                        events.push(NvimEvent::BufferTextChanged(self.text()));
                    }
                }
                "refmd_error" => {
                    if let Some(msg) = params
                        .first()
                        .and_then(|map| map.get("message"))
                        .and_then(Value::as_str)
                    {
                        events.push(NvimEvent::Error(msg.to_owned()));
                    }
                }
                "refmd_synced_tick" => {
                    if let Some(tick) = params
                        .first()
                        .and_then(|map| map.get("tick"))
                        .and_then(Value::as_u64)
                    {
                        self.ignored_ticks.insert(tick);
                    }
                }
                "nvim_buf_lines_event" => {
                    // [buf, changedtick, firstline, lastline, linedata, more]
                    if params.len() >= 5
                        && let (Some(first), Some(last), Some(linedata)) =
                            (params[2].as_i64(), params[3].as_i64(), params[4].as_array())
                    {
                        let tick = params[1].as_u64();
                        let more = params.get(5).and_then(Value::as_bool).unwrap_or(false);
                        let ignored = tick.is_some_and(|t| self.ignored_ticks.remove(&t));
                        if !ignored {
                            let replacement: Vec<String> = linedata
                                .iter()
                                .map(|v| v.as_str().unwrap_or_default().to_owned())
                                .collect();
                            let start = (first.max(0) as usize).min(self.lines.len());
                            let end = if last < 0 {
                                self.lines.len()
                            } else {
                                (last as usize).min(self.lines.len())
                            };
                            let end = end.max(start);
                            self.lines.splice(start..end, replacement);
                            self.pending_emit = true;
                        }
                        if !more && self.pending_emit {
                            self.pending_emit = false;
                            events.push(NvimEvent::BufferTextChanged(self.text()));
                        }
                    }
                }
                "refmd_state" => {
                    if let Some(map) = params.first() {
                        if let Some(mode) = map.get("mode").and_then(Value::as_str) {
                            let next_mode = NvimMode::from_nvim_code(mode);
                            if matches!(
                                next_mode,
                                NvimMode::Insert
                                    | NvimMode::Replace
                                    | NvimMode::Visual
                                    | NvimMode::VisualLine
                                    | NvimMode::VisualBlock
                            ) {
                                self.state.message = None;
                            }
                            self.state.mode = next_mode;
                        }
                        if let Some(line) = map.get("line").and_then(Value::as_u64) {
                            self.state.line = line as usize;
                        }
                        if let Some(col) = map.get("col").and_then(Value::as_u64) {
                            self.state.col = col as usize;
                        }
                        self.state.selection = map
                            .get("selection")
                            .and_then(Value::as_array)
                            .filter(|arr| arr.len() == 4)
                            .and_then(|arr| {
                                Some(NvimSelection {
                                    anchor_line: arr[0].as_u64()?.saturating_sub(1) as usize,
                                    anchor_col: arr[1].as_u64()? as usize,
                                    head_line: arr[2].as_u64()?.saturating_sub(1) as usize,
                                    head_col: arr[3].as_u64()? as usize,
                                })
                            });
                        self.state.search_matches = map
                            .get("search")
                            .and_then(Value::as_array)
                            .map(|items| {
                                items
                                    .iter()
                                    .filter_map(|item| {
                                        let arr = item.as_array()?;
                                        if arr.len() >= 3 {
                                            Some((
                                                arr[0].as_u64()? as usize,
                                                arr[1].as_u64()? as usize,
                                                arr[2].as_u64()? as usize,
                                            ))
                                        } else {
                                            None
                                        }
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        events.push(NvimEvent::StateChanged(self.state.clone()));
                    }
                }
                "refmd_action" => {
                    if let Some(name) = params
                        .first()
                        .and_then(|map| map.get("action"))
                        .and_then(Value::as_str)
                        && let Some(action) = NvimWorkbenchAction::from_name(name)
                    {
                        events.push(NvimEvent::WorkbenchAction(action));
                    }
                }
                "refmd_editor_action" => {
                    if let Some(map) = params.first()
                        && let Some(name) = map.get("action").and_then(Value::as_str)
                    {
                        let count = map.get("count").and_then(Value::as_u64).unwrap_or(1) as usize;
                        if let Some(action) = NvimEditorAction::from_name(name, count) {
                            events.push(NvimEvent::EditorAction(action));
                        }
                    }
                }
                "refmd_notify" => {
                    if let Some(msg) = params
                        .first()
                        .and_then(|map| map.get("message"))
                        .and_then(Value::as_str)
                        && !msg.trim().is_empty()
                    {
                        self.state.message = Some(msg.to_owned());
                        events.push(NvimEvent::StateChanged(self.state.clone()));
                    }
                }
                "refmd_clipboard_write" => {
                    if let Some(text) = params
                        .first()
                        .and_then(|map| map.get("text"))
                        .and_then(Value::as_str)
                    {
                        events.push(NvimEvent::ClipboardWrite(text.to_owned()));
                    }
                }
                "redraw" => {
                    let mut changed = false;
                    for batch in &params {
                        let Some(items) = batch.as_array() else {
                            continue;
                        };
                        let Some(ev_name) = items.first().and_then(Value::as_str) else {
                            continue;
                        };
                        match ev_name {
                            "cmdline_show" => {
                                if let Some(args) = items.last().and_then(Value::as_array) {
                                    // [content, pos, firstc, prompt, indent, level]
                                    let content = args
                                        .first()
                                        .and_then(Value::as_array)
                                        .map(|chunks| {
                                            chunks
                                                .iter()
                                                .filter_map(|c| c.as_array()?.get(1)?.as_str())
                                                .collect::<String>()
                                        })
                                        .unwrap_or_default();
                                    let pos =
                                        args.get(1).and_then(Value::as_u64).unwrap_or(0) as usize;
                                    let firstc = args.get(2).and_then(Value::as_str).unwrap_or("");
                                    let prompt = args.get(3).and_then(Value::as_str).unwrap_or("");
                                    self.state.cmdline = NvimCmdline {
                                        visible: true,
                                        prompt: if !firstc.is_empty() {
                                            firstc.to_owned()
                                        } else {
                                            prompt.to_owned()
                                        },
                                        content,
                                        pos,
                                    };
                                    self.state.mode = NvimMode::Command;
                                    changed = true;
                                }
                            }
                            "cmdline_pos" => {
                                if let Some(args) = items.last().and_then(Value::as_array)
                                    && let Some(pos) = args.first().and_then(Value::as_u64)
                                {
                                    self.state.cmdline.pos = pos as usize;
                                    changed = true;
                                }
                            }
                            "cmdline_hide" => {
                                if self.state.cmdline.visible {
                                    self.state.cmdline.visible = false;
                                    self.state.cmdline.content.clear();
                                    changed = true;
                                }
                            }
                            "msg_showcmd" => {
                                if let Some(args) = items.last().and_then(Value::as_array) {
                                    let text = args
                                        .first()
                                        .and_then(Value::as_array)
                                        .map(|chunks| {
                                            chunks
                                                .iter()
                                                .filter_map(|c| c.as_array()?.get(1)?.as_str())
                                                .collect::<String>()
                                        })
                                        .unwrap_or_default();
                                    let trimmed = text.trim().to_owned();
                                    if self.state.showcmd != trimmed {
                                        self.state.showcmd = trimmed;
                                        changed = true;
                                    }
                                }
                            }
                            "msg_show" => {
                                for args in items.iter().skip(1).filter_map(Value::as_array) {
                                    let text = args
                                        .get(1)
                                        .and_then(Value::as_array)
                                        .map(|chunks| {
                                            chunks
                                                .iter()
                                                .filter_map(|c| c.as_array()?.get(1)?.as_str())
                                                .collect::<String>()
                                        })
                                        .unwrap_or_default();
                                    if !text.trim().is_empty() {
                                        self.state.message = Some(text);
                                        changed = true;
                                    }
                                }
                            }
                            "msg_clear" if self.state.message.take().is_some() => {
                                changed = true;
                            }
                            _ => {}
                        }
                    }
                    if changed {
                        events.push(NvimEvent::StateChanged(self.state.clone()));
                    }
                }
                _ => {}
            },
        }
        events
    }
}

/// Converts a Neovim `(0-based line, 0-based UTF-8 byte column)` into a
/// byte offset within `text`, clamped to a valid UTF-8 character boundary.
pub fn nvim_pos_to_byte_offset(text: &str, line: usize, byte_col: usize) -> usize {
    let mut offset = 0usize;
    for (idx, segment) in text.split('\n').enumerate() {
        if idx == line {
            let mut col = byte_col.min(segment.len());
            while col > 0 && !segment.is_char_boundary(col) {
                col -= 1;
            }
            return offset + col;
        }
        offset += segment.len() + 1;
    }
    text.len()
}

/// Converts a byte offset within `text` into Neovim's
/// `(0-based line, 0-based UTF-8 byte column)`.
pub fn byte_offset_to_nvim_pos(text: &str, offset: usize) -> (usize, usize) {
    let mut clamped = offset.min(text.len());
    while clamped > 0 && !text.is_char_boundary(clamped) {
        clamped -= 1;
    }
    let before = &text[..clamped];
    let line = before.bytes().filter(|&b| b == b'\n').count();
    let col = match before.rfind('\n') {
        Some(pos) => clamped - pos - 1,
        None => clamped,
    };
    (line, col)
}

/// Returns the byte range covering the single UTF-8 character under the Neovim
/// cursor for block-cursor rendering in Normal / Replace / OperatorPending
/// modes. Returns `None` when the line is empty or the cursor is past the end.
pub fn block_cursor_byte_range(
    text: &str,
    line: usize,
    col: usize,
) -> Option<std::ops::Range<usize>> {
    let start = nvim_pos_to_byte_offset(text, line, col);
    let rest = text.get(start..)?;
    let ch = rest.chars().next()?;
    if ch == '\n' {
        return None;
    }
    Some(start..start + ch.len_utf8())
}

/// Returns byte ranges to highlight for an active Visual / V-LINE / V-BLOCK
/// selection in `text`.
pub fn visual_byte_ranges(
    text: &str,
    mode: NvimMode,
    sel: NvimSelection,
) -> Vec<std::ops::Range<usize>> {
    let mut a = (sel.anchor_line, sel.anchor_col);
    let mut b = (sel.head_line, sel.head_col);
    if a > b {
        std::mem::swap(&mut a, &mut b);
    }
    match mode {
        NvimMode::Visual => {
            let start = nvim_pos_to_byte_offset(text, a.0, a.1);
            let mut end = nvim_pos_to_byte_offset(text, b.0, b.1);
            if let Some(ch) = text.get(end..).and_then(|s| s.chars().next())
                && ch != '\n'
            {
                end += ch.len_utf8();
            }
            if start < end {
                std::iter::once(start..end).collect()
            } else {
                Vec::new()
            }
        }
        NvimMode::VisualLine => {
            let start = nvim_pos_to_byte_offset(text, a.0, 0);
            let end_line_start = nvim_pos_to_byte_offset(text, b.0, 0);
            let end_line_len = text
                .get(end_line_start..)
                .and_then(|s| s.find('\n'))
                .unwrap_or_else(|| text.len().saturating_sub(end_line_start));
            let end = end_line_start + end_line_len;
            if start < end {
                std::iter::once(start..end).collect()
            } else {
                Vec::new()
            }
        }
        NvimMode::VisualBlock => {
            let (min_line, max_line) = (
                sel.anchor_line.min(sel.head_line),
                sel.anchor_line.max(sel.head_line),
            );
            let lines: Vec<&str> = text.split('\n').collect();
            let anchor_vcol = lines.get(sel.anchor_line).map_or(sel.anchor_col, |l| {
                byte_col_to_display_col(l, sel.anchor_col)
            });
            let head_vcol = lines
                .get(sel.head_line)
                .map_or(sel.head_col, |l| byte_col_to_display_col(l, sel.head_col));
            let (min_vcol, max_vcol) = (anchor_vcol.min(head_vcol), anchor_vcol.max(head_vcol));
            let mut ranges = Vec::new();
            for line in min_line..=max_line {
                let Some(line_text) = lines.get(line) else {
                    continue;
                };
                let line_clean = line_text.trim_end_matches('\r');
                if line_clean.is_empty() {
                    continue;
                }
                let Some((start_rel, end_rel)) =
                    display_col_range_to_bytes(line_clean, min_vcol, max_vcol)
                else {
                    continue;
                };
                let line_start = nvim_pos_to_byte_offset(text, line, 0);
                if start_rel < end_rel {
                    ranges.push((line_start + start_rel)..(line_start + end_rel));
                }
            }
            ranges
        }
        _ => Vec::new(),
    }
}

/// Converts Neovim `hlsearch` / `incsearch` match tuples `(0-based line, start_col, end_col)`
/// into document UTF-8 byte ranges for decoration rendering.
pub fn search_match_byte_ranges(
    text: &str,
    matches: &[(usize, usize, usize)],
) -> Vec<std::ops::Range<usize>> {
    if matches.is_empty() {
        return Vec::new();
    }
    let mut line_starts = Vec::new();
    let mut offset = 0usize;
    for seg in text.split('\n') {
        line_starts.push((offset, seg.len()));
        offset += seg.len() + 1;
    }
    let mut out = Vec::with_capacity(matches.len());
    for &(line, s_col, e_col) in matches {
        let Some(&(base, len)) = line_starts.get(line) else {
            continue;
        };
        let s = text.floor_char_boundary((base + s_col.min(len)).min(text.len()));
        let e = text.floor_char_boundary((base + e_col.min(len)).min(text.len()));
        if s < e {
            out.push(s..e);
        }
    }
    out
}

fn char_display_width(ch: char) -> usize {
    let cp = ch as u32;
    if ch == '\t' {
        return 4;
    }
    if cp < 0x20 || cp == 0x7F {
        return 0;
    }
    if (0x1100..=0x115F).contains(&cp)
        || (0x2E80..=0xA4CF).contains(&cp)
        || (0xAC00..=0xD7A3).contains(&cp)
        || (0xF900..=0xFAFF).contains(&cp)
        || (0xFE10..=0xFE19).contains(&cp)
        || (0xFE30..=0xFE6F).contains(&cp)
        || (0xFF00..=0xFF60).contains(&cp)
        || (0xFFE0..=0xFFE6).contains(&cp)
        || (0x1F300..=0x1FAFF).contains(&cp)
        || (0x20000..=0x2FFFD).contains(&cp)
    {
        2
    } else {
        1
    }
}

fn byte_col_to_display_col(line: &str, byte_col: usize) -> usize {
    let clamped = line.floor_char_boundary(byte_col.min(line.len()));
    line[..clamped].chars().map(char_display_width).sum()
}

fn display_col_range_to_bytes(
    line: &str,
    min_vcol: usize,
    max_vcol: usize,
) -> Option<(usize, usize)> {
    let mut vcol = 0usize;
    let mut start_byte: Option<usize> = None;
    let mut end_byte: Option<usize> = None;
    for (idx, ch) in line.char_indices() {
        let w = char_display_width(ch).max(1);
        let char_end_vcol = vcol + w - 1;
        if char_end_vcol >= min_vcol && vcol <= max_vcol {
            if start_byte.is_none() {
                start_byte = Some(idx);
            }
            end_byte = Some(idx + ch.len_utf8());
        }
        vcol += w;
        if vcol > max_vcol {
            break;
        }
    }
    Some((start_byte?, end_byte?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suppresses_echo_by_changedtick_and_buffers_split_chunks() {
        let mut bridge = NvimBridge::new();
        assert!(bridge.push_document_text("alpha\nbeta", None).is_some());
        // Neovim notifies synced tick before/with the buf_lines_event.
        let synced = RpcMessage::Notification {
            method: "refmd_synced_tick".into(),
            params: vec![Value::Map(vec![(Value::from("tick"), Value::Uint(2))])],
        };
        assert!(bridge.handle_rpc(synced).is_empty());

        let echo = RpcMessage::Notification {
            method: "nvim_buf_lines_event".into(),
            params: vec![
                Value::Uint(1),
                Value::Uint(2),
                Value::Int(0),
                Value::Int(1),
                Value::Array(vec![Value::from("alpha"), Value::from("beta")]),
                Value::Bool(false),
            ],
        };
        assert!(bridge.handle_rpc(echo).is_empty());

        // Split edit (more = true, then more = false) emits only once.
        let part1 = RpcMessage::Notification {
            method: "nvim_buf_lines_event".into(),
            params: vec![
                Value::Uint(1),
                Value::Uint(3),
                Value::Int(1),
                Value::Int(2),
                Value::Array(vec![Value::from("gamma")]),
                Value::Bool(true),
            ],
        };
        assert!(bridge.handle_rpc(part1).is_empty());
        let part2 = RpcMessage::Notification {
            method: "nvim_buf_lines_event".into(),
            params: vec![
                Value::Uint(1),
                Value::Uint(3),
                Value::Int(2),
                Value::Int(2),
                Value::Array(vec![Value::from("delta")]),
                Value::Bool(false),
            ],
        };
        assert_eq!(
            bridge.handle_rpc(part2),
            vec![NvimEvent::BufferTextChanged("alpha\ngamma\ndelta".into())]
        );
    }

    #[test]
    fn converts_utf8_byte_positions_for_japanese_and_emoji() {
        let text = "こんにちは\n🦀abc";
        // Line 0: "こん" is 6 bytes.
        assert_eq!(nvim_pos_to_byte_offset(text, 0, 6), 6);
        // Mid-character byte offset clamps down to a valid boundary.
        assert_eq!(nvim_pos_to_byte_offset(text, 0, 7), 6);
        assert_eq!(byte_offset_to_nvim_pos(text, 6), (0, 6));
        // Line 1 starts after "こんにちは\n" (15 + 1 = 16 bytes); "🦀" is 4 bytes.
        assert_eq!(nvim_pos_to_byte_offset(text, 1, 4), 20);
        assert_eq!(byte_offset_to_nvim_pos(text, 20), (1, 4));
    }

    #[test]
    fn parses_cmdline_and_workbench_actions() {
        let mut bridge = NvimBridge::new();
        let redraw = RpcMessage::Notification {
            method: "redraw".into(),
            params: vec![Value::Array(vec![
                Value::from("cmdline_show"),
                Value::Array(vec![
                    Value::Array(vec![Value::Array(vec![
                        Value::Uint(0),
                        Value::from("%s/foo/bar/g"),
                    ])]),
                    Value::Uint(12),
                    Value::from(":"),
                    Value::from(""),
                    Value::Uint(0),
                    Value::Uint(1),
                ]),
            ])],
        };
        let events = bridge.handle_rpc(redraw);
        assert_eq!(events.len(), 1);
        assert!(bridge.state().cmdline.visible);
        assert_eq!(bridge.state().cmdline.prompt, ":");
        assert_eq!(bridge.state().cmdline.content, "%s/foo/bar/g");

        let action = RpcMessage::Notification {
            method: "refmd_action".into(),
            params: vec![Value::Map(vec![(
                Value::from("action"),
                Value::from("vsplit"),
            )])],
        };
        assert_eq!(
            bridge.handle_rpc(action),
            vec![NvimEvent::WorkbenchAction(NvimWorkbenchAction::Vsplit)]
        );
    }

    #[test]
    fn computes_block_cursor_and_visual_ranges() {
        let text = "hello\n世界\nabc";
        assert_eq!(block_cursor_byte_range(text, 0, 1), Some(1..2));
        // "世" starts at byte 6 and is 3 bytes wide.
        assert_eq!(block_cursor_byte_range(text, 1, 0), Some(6..9));
        assert_eq!(block_cursor_byte_range(text, 0, 5), None);

        let sel = NvimSelection {
            anchor_line: 0,
            anchor_col: 1,
            head_line: 1,
            head_col: 0,
        };
        assert_eq!(visual_byte_ranges(text, NvimMode::Visual, sel), vec![1..9]);
        assert_eq!(
            visual_byte_ranges(text, NvimMode::VisualLine, sel),
            vec![0..12]
        );
        // CJK display-width alignment in VisualBlock:
        // line 0: "abあいcd" (vcols: a=0, b=1, あ=2..3, い=4..5, c=6, d=7)
        // line 1: "01234567" (vcols: 0=0..7)
        // Selecting from line 0 byte 2 ('あ', vcol 2) to line 1 byte 5 ('5', vcol 5)
        // covers "あい" on line 0 and "2345" on line 1.
        let cjk_text = "abあいcd\n01234567";
        let cjk_sel = NvimSelection {
            anchor_line: 0,
            anchor_col: 2,
            head_line: 1,
            head_col: 5,
        };
        let ranges = visual_byte_ranges(cjk_text, NvimMode::VisualBlock, cjk_sel);
        assert_eq!(
            ranges
                .iter()
                .map(|r| &cjk_text[r.clone()])
                .collect::<Vec<_>>(),
            vec!["あい", "2345"]
        );
        assert_eq!(
            search_match_byte_ranges(
                "foo 日本語 foo\nbar foo",
                &[(0, 0, 3), (0, 14, 17), (1, 4, 7)]
            ),
            vec![0..3, 14..17, 22..25]
        );
    }
}
