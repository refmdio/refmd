//! Neovim (`nvim-wasm`) GPUI editor integration layer: re-exports the pure
//! RPC bridge and plugin loader from [`refmd_nvim::bridge`], adds GPUI cursor
//! highlight styling and wrapped display-line motion calculation, and defines
//! the platform-neutral [`NvimRuntime`] trait.

pub mod display_motion;
pub use refmd_nvim::bridge::*;
pub use refmd_nvim::protocol;

/// Highlight style for the Neovim block/replace cursor in both source and
/// rendered editors.
pub fn cursor_highlight(mode: NvimMode, cx: &gpui_kit::App) -> gpui_kit::HighlightStyle {
    use gpui_kit::component::ActiveTheme as _;
    let primary = cx.theme().primary;
    if matches!(mode, NvimMode::Replace) {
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
