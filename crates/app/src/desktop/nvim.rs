//! Desktop Neovim GPUI adapter over [`refmd_nvim::native`].
//!
//! Connects the Wasmtime WASI Neovim process to [`crate::shared::nvim::NvimBridge`]
//! and [`crate::shared::nvim::NvimRuntime`].

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use refmd_nvim::native::{self, NvimWasiProcess};
use refmd_nvim::protocol::{self, BOOTSTRAP_LUA, RpcMessage};

use crate::shared::nvim::{NvimBridge, NvimConfig, NvimEvent};

pub use refmd_nvim::native::{cache_root, extract_runtime};

/// Ensures `nvim-opt.wasm` and `nvim-runtime-min.tar.gz` are present locally,
/// downloading and SHA-256 verifying them from `server_origin` (or the pinned
/// upstream release) into `root` if missing.
pub fn ensure_assets(server_origin: Option<&str>, root: &Path) -> Result<PathBuf, String> {
    native::ensure_assets(server_origin, root, |url| {
        refmd_engine::session::http::fetch_https_bytes(
            url,
            "application/octet-stream",
            concat!("RefMD/", env!("CARGO_PKG_VERSION")),
        )
    })
}

/// Handle to a running Neovim WASI instance on desktop.
pub struct DesktopNvim {
    process: NvimWasiProcess,
    bridge: Arc<Mutex<NvimBridge>>,
    events_rx: std::sync::mpsc::Receiver<NvimEvent>,
    ready: Arc<AtomicBool>,
    wakers: Arc<Mutex<Vec<futures::channel::mpsc::UnboundedSender<()>>>>,
}

impl DesktopNvim {
    /// Starts `nvim-opt.wasm` with `runtime_root` preopened at `/nvim`.
    #[cfg(test)]
    pub fn start(wasm_path: &Path, runtime_root: &Path) -> Result<Self, String> {
        Self::start_with_config(wasm_path, runtime_root, NvimConfig::default())
    }

    /// Starts `nvim-opt.wasm` with `runtime_root` preopened at `/nvim` and
    /// loads the given user `init.lua` and Pure Lua plugins after bootstrap.
    pub fn start_with_config(
        wasm_path: &Path,
        runtime_root: &Path,
        config: NvimConfig,
    ) -> Result<Self, String> {
        let (events_tx, events_rx) = std::sync::mpsc::channel::<NvimEvent>();
        let bridge = Arc::new(Mutex::new(NvimBridge::new()));

        let bootstrap_id;
        let mut initial_frames = Vec::new();
        {
            let mut b = bridge.lock().map_err(|_| "bridge lock poisoned")?;
            let id1 = b.next_id();
            let id2 = b.next_id();
            initial_frames.push(protocol::encode_ui_attach(id1, 120, 40));
            initial_frames.push(protocol::encode_exec_lua(id2, BOOTSTRAP_LUA, Vec::new()));
            if !config.is_empty() {
                let id3 = b.next_id();
                bootstrap_id = id3;
                let plugins = config.flattened_modules();
                initial_frames.push(protocol::encode_load_user_config(
                    id3,
                    &config.init_lua,
                    &plugins,
                ));
            } else {
                bootstrap_id = id2;
            }
        }

        let ready = Arc::new(AtomicBool::new(false));
        let wakers: Arc<Mutex<Vec<futures::channel::mpsc::UnboundedSender<()>>>> =
            Arc::new(Mutex::new(Vec::new()));

        let stdin_slot: Arc<Mutex<Option<native::StdinHandle>>> = Arc::new(Mutex::new(None));
        let stdin_slot_cb = stdin_slot.clone();
        let bridge_cb = bridge.clone();
        let events_cb = events_tx;
        let ready_cb = ready.clone();
        let wakers_cb = wakers.clone();
        let mut ready_sent = false;

        let process =
            NvimWasiProcess::spawn(wasm_path, runtime_root, initial_frames, move |msg| {
                let mut emitted = false;
                match msg {
                    Ok(rpc) => {
                        let is_bootstrap_done = matches!(
                            &rpc,
                            RpcMessage::Response { msgid, .. } if *msgid == bootstrap_id
                        );
                        let events = bridge_cb
                            .lock()
                            .map(|mut b| b.handle_rpc(rpc))
                            .unwrap_or_default();
                        for ev in events {
                            let display_motion_msgid = match &ev {
                                NvimEvent::DisplayMotionRequest(req) => Some(req.msgid),
                                _ => None,
                            };
                            if events_cb.send(ev).is_err() {
                                if let Some(msgid) = display_motion_msgid
                                    && let Ok(guard) = stdin_slot_cb.lock()
                                    && let Some(stdin) = guard.as_ref()
                                {
                                    let frame =
                                        NvimBridge::encode_display_motion_response(msgid, None);
                                    stdin.push(&frame);
                                }
                                continue;
                            }
                            emitted = true;
                        }
                        if is_bootstrap_done && !ready_sent {
                            ready_sent = true;
                            ready_cb.store(true, Ordering::Release);
                            emitted = true;
                            let _ = events_cb.send(NvimEvent::Ready);
                        }
                    }
                    Err(err) => {
                        emitted = true;
                        let _ = events_cb.send(NvimEvent::Error(err));
                    }
                }
                if emitted && let Ok(mut list) = wakers_cb.lock() {
                    list.retain(|tx| tx.unbounded_send(()).is_ok());
                }
            })?;
        if let Ok(mut guard) = stdin_slot.lock() {
            *guard = Some(process.stdin_handle());
        }

        Ok(Self {
            process,
            bridge,
            events_rx,
            ready,
            wakers,
        })
    }

    /// Sends raw keys in Neovim `nvim_input` notation (e.g. `"ihello<Esc>"`).
    pub fn send_input(&self, keys: &str) {
        self.process.push_stdin(&protocol::encode_input(keys));
    }

    /// Synchronizes RefMD document text into Neovim using minimal line diffs.
    pub fn sync_text(&self, text: &str, cursor: Option<(usize, usize)>) {
        if let Ok(mut bridge) = self.bridge.lock()
            && let Some(frame) = bridge.push_document_text(text, cursor)
        {
            self.process.push_stdin(&frame);
        }
    }

    /// Drains all pending events from Neovim without blocking.
    pub fn drain_events(&self) -> Vec<NvimEvent> {
        let mut out = Vec::new();
        while let Ok(ev) = self.events_rx.try_recv() {
            out.push(ev);
        }
        out
    }

    /// Waits up to `timeout` for the next event (used by tests).
    #[cfg(test)]
    pub fn recv_event(&self, timeout: std::time::Duration) -> Option<NvimEvent> {
        self.events_rx.recv_timeout(timeout).ok()
    }
}

impl crate::shared::nvim::NvimRuntime for DesktopNvim {
    fn is_ready(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }

    fn send_input(&self, keys: &str) {
        DesktopNvim::send_input(self, keys);
    }

    fn sync_text(&self, text: &str, cursor: Option<(usize, usize)>) {
        DesktopNvim::sync_text(self, text, cursor);
    }

    fn switch_document(&self, doc_key: &str, text: &str, cursor: Option<(usize, usize)>) {
        if let Ok(mut bridge) = self.bridge.lock()
            && let Some(frame) = bridge.push_switch_document(doc_key, text, cursor)
        {
            self.process.push_stdin(&frame);
        }
    }

    fn sync_text_and_input(&self, text: &str, cursor: Option<(usize, usize)>, keys: &str) {
        if let Ok(mut bridge) = self.bridge.lock()
            && let Some(frame) = bridge.push_document_text_with_input(text, cursor, Some(keys))
        {
            self.process.push_stdin(&frame);
        }
    }

    fn set_cursor(&self, line: usize, col: usize) {
        if let Ok(mut bridge) = self.bridge.lock() {
            let frame = bridge.push_cursor(line, col);
            self.process.push_stdin(&frame);
        }
    }

    fn set_clipboard(&self, text: &str, keys: Option<&str>) {
        if let Ok(mut bridge) = self.bridge.lock() {
            let frame = bridge.push_clipboard(text, keys);
            self.process.push_stdin(&frame);
        }
    }

    fn respond_display_motion(&self, msgid: u64, target: Option<(usize, usize)>) {
        let frame = NvimBridge::encode_display_motion_response(msgid, target);
        self.process.push_stdin(&frame);
    }

    fn set_viewport(&self, cols: u64, rows: u64, has_display_lines: bool) {
        if let Ok(mut bridge) = self.bridge.lock()
            && let Some(frame) = bridge.push_viewport(cols, rows, has_display_lines)
        {
            self.process.push_stdin(&frame);
        }
    }

    fn drain_events(&self) -> Vec<NvimEvent> {
        DesktopNvim::drain_events(self)
    }

    fn subscribe_wake(&self) -> futures::channel::mpsc::UnboundedReceiver<()> {
        let (tx, rx) = futures::channel::mpsc::unbounded();
        let _ = tx.unbounded_send(());
        if let Ok(mut list) = self.wakers.lock() {
            list.push(tx);
        }
        rx
    }
}

#[cfg(test)]
#[path = "tests/nvim_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/nvim_editor_tests.rs"]
mod editor_tests;

#[cfg(test)]
#[path = "tests/nvim_rendered_tests.rs"]
mod rendered_tests;
