//! Desktop Neovim WASI runner: executes the pinned `nvim-opt.wasm` binary in
//! Wasmtime (`wasmtime-wasi` preview1) on a background thread and bridges
//! MessagePack-RPC directly over in-memory WASI streams to
//! [`crate::shared::nvim::NvimBridge`].

use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use flate2::read::GzDecoder;
use wasmtime::{Caller, Config, Engine, Linker, Module, Store};
use wasmtime_wasi::cli::{IsTerminal, StdoutStream};
use wasmtime_wasi::p1::{self, WasiP1Ctx};
use wasmtime_wasi::p2::{OutputStream, Pollable, StreamError, StreamResult};
use wasmtime_wasi::{FsPerms, WasiCtxBuilder};

use crate::shared::nvim::msgpack::decode_one;
use crate::shared::nvim::protocol::{self, BOOTSTRAP_LUA, RpcMessage};
use crate::shared::nvim::{NvimBridge, NvimEvent};

/// Pinned `MuNeNiCK/nvim-wasm` release version and asset digests.
pub const NVIM_WASM_VERSION: &str = "v0.1.1";
pub const NVIM_WASM_SHA256: &str =
    "80626cdc80d5eb7da65e7540047c3a18eca667f4d195797dac59c580a32ef8d4";
pub const NVIM_RUNTIME_SHA256: &str =
    "cf1275f1e103905f924a0be91c55455877c78ec9008f7896b68011ff9ae44ea9";

/// WASI `errno::again` (EAGAIN), expected by `libuv-wasi` when stdin has no
/// bytes queued yet.
const WASI_ERRNO_AGAIN: i32 = 6;
const WASI_ERRNO_FAULT: i32 = 21;

/// Extracts `nvim-runtime-min.tar.gz` into `root` (`root/runtime/...`,
/// `root/home/...`, `root/tmp/`) if not already extracted.
pub fn extract_runtime(archive_path: &Path, root: &Path) -> Result<(), String> {
    let marker = root.join(".extracted-v0.1.1");
    if marker.exists() {
        return Ok(());
    }
    std::fs::create_dir_all(root.join("home/.config/nvim")).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(root.join("home/.local/share")).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(root.join("home/.local/state/nvim")).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(root.join("tmp")).map_err(|e| e.to_string())?;

    let file = std::fs::File::open(archive_path).map_err(|e| e.to_string())?;
    let decoder = GzDecoder::new(file);
    let mut archive = tar::Archive::new(decoder);
    archive.unpack(root).map_err(|e| e.to_string())?;
    std::fs::write(&marker, b"ok").map_err(|e| e.to_string())?;
    Ok(())
}

/// Handle to a running Neovim WASI instance on desktop.
pub struct DesktopNvim {
    stdin: Arc<StdinQueue>,
    bridge: Arc<Mutex<NvimBridge>>,
    events_rx: std::sync::mpsc::Receiver<NvimEvent>,
    ready: Arc<AtomicBool>,
}

impl Drop for DesktopNvim {
    fn drop(&mut self) {
        self.stdin.close();
    }
}

impl DesktopNvim {
    /// Starts `nvim-opt.wasm` with `runtime_root` preopened at `/nvim`.
    pub fn start(wasm_path: &Path, runtime_root: &Path) -> Result<Self, String> {
        let wasm_bytes = std::fs::read(wasm_path).map_err(|e| e.to_string())?;
        let stdin = Arc::new(StdinQueue::new());
        let (events_tx, events_rx) = std::sync::mpsc::channel::<NvimEvent>();
        let bridge = Arc::new(Mutex::new(NvimBridge::new()));

        let bootstrap_id;
        // Queue initial RPC bootstrap frames before guest starts reading.
        {
            let mut b = bridge.lock().map_err(|_| "bridge lock poisoned")?;
            let id1 = b.next_id();
            let id2 = b.next_id();
            bootstrap_id = id2;
            stdin.push(&protocol::encode_ui_attach(id1, 120, 40));
            stdin.push(&protocol::encode_exec_lua(id2, BOOTSTRAP_LUA, Vec::new()));
        }

        let stdin_for_guest = stdin.clone();
        let ready = Arc::new(AtomicBool::new(false));
        let stdout_sink = RpcStdoutSink::new(
            bridge.clone(),
            events_tx.clone(),
            bootstrap_id,
            ready.clone(),
        );
        let root = runtime_root.to_path_buf();
        let events_for_guest = events_tx;

        std::thread::Builder::new()
            .name("refmd-nvim-wasi".into())
            .spawn(move || {
                if let Err(err) = run_wasi(&wasm_bytes, &root, stdin_for_guest, stdout_sink) {
                    let _ = events_for_guest.send(NvimEvent::Error(err));
                }
            })
            .map_err(|e| e.to_string())?;

        Ok(Self {
            stdin,
            bridge,
            events_rx,
            ready,
        })
    }

    /// Sends raw keys in Neovim `nvim_input` notation (e.g. `"ihello<Esc>"`).
    pub fn send_input(&self, keys: &str) {
        self.stdin.push(&protocol::encode_input(keys));
    }

    /// Synchronizes RefMD document text into Neovim using minimal line diffs.
    pub fn sync_text(&self, text: &str, cursor: Option<(usize, usize)>) {
        if let Ok(mut bridge) = self.bridge.lock()
            && let Some(frame) = bridge.push_document_text(text, cursor)
        {
            self.stdin.push(&frame);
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

    fn set_cursor(&self, line: usize, col: usize) {
        if let Ok(mut bridge) = self.bridge.lock() {
            let frame = bridge.push_cursor(line, col);
            self.stdin.push(&frame);
        }
    }

    fn drain_events(&self) -> Vec<NvimEvent> {
        DesktopNvim::drain_events(self)
    }
}

struct NvimHost {
    wasi: WasiP1Ctx,
    stdin: Arc<StdinQueue>,
}

fn run_wasi(
    wasm_bytes: &[u8],
    runtime_root: &Path,
    stdin: Arc<StdinQueue>,
    stdout: RpcStdoutSink,
) -> Result<(), String> {
    let mut config = Config::new();
    config.wasm_exceptions(true);
    let cache_dir = runtime_root.join("wasmtime-cache");
    if std::fs::create_dir_all(&cache_dir).is_ok() {
        let mut cache_config = wasmtime::CacheConfig::new();
        cache_config.with_directory(&cache_dir);
        if let Ok(cache) = wasmtime::Cache::new(cache_config) {
            config.cache(Some(cache));
        }
    }
    let engine = Engine::new(&config).map_err(|e| format!("{e:#}"))?;
    let module = Module::new(&engine, wasm_bytes).map_err(|e| format!("{e:#}"))?;

    let mut wasi_builder = WasiCtxBuilder::new();
    wasi_builder
        .args(&[
            "nvim",
            "--headless",
            "--embed",
            "-u",
            "NORC",
            "-i",
            "NONE",
            "-n",
        ])
        .env("VIMRUNTIME", "/nvim/runtime")
        .env("HOME", "/nvim/home")
        .env("PWD", "/nvim")
        .env("XDG_CONFIG_HOME", "/nvim/home/.config")
        .env("XDG_DATA_HOME", "/nvim/home/.local/share")
        .env("XDG_STATE_HOME", "/nvim/home/.local/state")
        .env("TMPDIR", "/nvim/tmp")
        .env("COLUMNS", "120")
        .env("LINES", "40")
        .stdout(stdout)
        .preopened_dir(runtime_root, "/nvim", FsPerms::ReadWrite)
        .map_err(|e| format!("{e:#}"))?;

    let mut store = Store::new(
        &engine,
        NvimHost {
            wasi: wasi_builder.build_p1(),
            stdin,
        },
    );

    let mut linker: Linker<NvimHost> = Linker::new(&engine);
    linker.allow_shadowing(true);
    p1::add_to_linker_sync(&mut linker, |host| &mut host.wasi).map_err(|e| format!("{e:#}"))?;

    // Grab the standard p1 `fd_read` so we can delegate non-stdin descriptors
    // while serving fd 0 non-blockingly with WASI_ERRNO_AGAIN.
    let orig_fd_read = linker
        .get(&mut store, "wasi_snapshot_preview1", "fd_read")
        .map_err(|e| format!("{e:#}"))?
        .into_func()
        .ok_or_else(|| "missing wasi_snapshot_preview1::fd_read".to_owned())?
        .typed::<(i32, i32, i32, i32), i32>(&store)
        .map_err(|e| format!("{e:#}"))?;

    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "fd_read",
            move |mut caller: Caller<'_, NvimHost>,
                  fd: i32,
                  iovs: i32,
                  iovs_len: i32,
                  nread_ptr: i32|
                  -> i32 {
                if fd != 0 {
                    return orig_fd_read
                        .call(&mut caller, (fd, iovs, iovs_len, nread_ptr))
                        .unwrap_or(WASI_ERRNO_FAULT);
                }
                nonblocking_stdin_read(&mut caller, iovs, iovs_len, nread_ptr)
            },
        )
        .map_err(|e| format!("{e:#}"))?;

    // The 4 non-WASI shims imported by nvim-wasm.
    linker
        .func_wrap("env", "flock", |_: i32, _: i32| -> i32 { 0 })
        .map_err(|e| format!("{e:#}"))?;
    linker
        .func_wrap("env", "getpid", || -> i32 { 1 })
        .map_err(|e| format!("{e:#}"))?;
    linker
        .func_wrap("env", "uv_utf16_length_as_wtf8", |_: i32, _: i32| -> i32 {
            0
        })
        .map_err(|e| format!("{e:#}"))?;
    linker
        .func_wrap("env", "clock", || -> i64 { 0 })
        .map_err(|e| format!("{e:#}"))?;

    let instance = linker
        .instantiate(&mut store, &module)
        .map_err(|e| format!("{e:#}"))?;
    let start = instance
        .get_typed_func::<(), ()>(&mut store, "_start")
        .map_err(|e| format!("{e:#}"))?;
    match start.call(&mut store, ()) {
        Ok(()) => Ok(()),
        Err(err) => {
            if let Some(exit) = err.downcast_ref::<wasmtime_wasi::I32Exit>()
                && exit.0 == 0
            {
                return Ok(());
            }
            Err(format!("{err:#}"))
        }
    }
}

fn nonblocking_stdin_read(
    caller: &mut Caller<'_, NvimHost>,
    iovs: i32,
    iovs_len: i32,
    nread_ptr: i32,
) -> i32 {
    let Some(mem) = caller.get_export("memory").and_then(|e| e.into_memory()) else {
        return WASI_ERRNO_FAULT;
    };
    let mut total_cap = 0usize;
    let mut slices = Vec::new();
    for i in 0..(iovs_len.max(0) as usize) {
        let entry = (iovs as usize) + i * 8;
        let mut header = [0u8; 8];
        if mem.read(&*caller, entry, &mut header).is_err() {
            return WASI_ERRNO_FAULT;
        }
        let ptr = u32::from_le_bytes([header[0], header[1], header[2], header[3]]) as usize;
        let len = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
        if len > 0 {
            slices.push((ptr, len));
            total_cap = total_cap.saturating_add(len);
        }
    }
    let data = match caller.data().stdin.try_pop(total_cap) {
        StdinRead::Data(bytes) => bytes,
        StdinRead::Eof => Vec::new(),
        StdinRead::WouldBlock => return WASI_ERRNO_AGAIN,
    };
    let mut written = 0usize;
    for (ptr, len) in slices {
        if written >= data.len() {
            break;
        }
        let take = len.min(data.len() - written);
        if mem
            .write(&mut *caller, ptr, &data[written..written + take])
            .is_err()
        {
            return WASI_ERRNO_FAULT;
        }
        written += take;
    }
    let nread_bytes = (written as u32).to_le_bytes();
    if mem
        .write(&mut *caller, nread_ptr as usize, &nread_bytes)
        .is_err()
    {
        return WASI_ERRNO_FAULT;
    }
    0
}

enum StdinRead {
    Data(Vec<u8>),
    WouldBlock,
    Eof,
}

/// Thread-safe byte queue feeding non-blocking WASI stdin.
struct StdinQueue {
    state: Mutex<(VecDeque<u8>, bool)>,
}

impl StdinQueue {
    fn new() -> Self {
        Self {
            state: Mutex::new((VecDeque::new(), false)),
        }
    }

    fn push(&self, bytes: &[u8]) {
        if let Ok(mut guard) = self.state.lock()
            && !guard.1
        {
            guard.0.extend(bytes);
        }
    }

    fn try_pop(&self, max_len: usize) -> StdinRead {
        let Ok(mut guard) = self.state.lock() else {
            return StdinRead::Eof;
        };
        if guard.0.is_empty() {
            return if guard.1 {
                StdinRead::Eof
            } else {
                StdinRead::WouldBlock
            };
        }
        let n = max_len.min(guard.0.len());
        StdinRead::Data(guard.0.drain(..n).collect())
    }

    fn close(&self) {
        if let Ok(mut guard) = self.state.lock() {
            guard.1 = true;
        }
    }
}

/// Zero-buffering WASI stdout sink that decodes MessagePack-RPC frames inline.
#[derive(Clone)]
struct RpcStdoutSink {
    state: Arc<Mutex<StdoutState>>,
}

struct StdoutState {
    buf: Vec<u8>,
    bootstrap_id: u64,
    ready_sent: bool,
    ready_flag: Arc<AtomicBool>,
    bridge: Arc<Mutex<NvimBridge>>,
    events: std::sync::mpsc::Sender<NvimEvent>,
}

impl RpcStdoutSink {
    fn new(
        bridge: Arc<Mutex<NvimBridge>>,
        events: std::sync::mpsc::Sender<NvimEvent>,
        bootstrap_id: u64,
        ready_flag: Arc<AtomicBool>,
    ) -> Self {
        Self {
            state: Arc::new(Mutex::new(StdoutState {
                buf: Vec::new(),
                bootstrap_id,
                ready_sent: false,
                ready_flag,
                bridge,
                events,
            })),
        }
    }
}

impl IsTerminal for RpcStdoutSink {
    fn is_terminal(&self) -> bool {
        false
    }
}

impl StdoutStream for RpcStdoutSink {
    fn p2_stream(&self) -> Box<dyn OutputStream> {
        Box::new(self.clone())
    }

    fn async_stream(&self) -> Box<dyn tokio::io::AsyncWrite + Send + Sync> {
        Box::new(tokio::io::sink())
    }
}

#[wasmtime_wasi::async_trait]
impl Pollable for RpcStdoutSink {
    async fn ready(&mut self) {}
}

impl OutputStream for RpcStdoutSink {
    fn write(&mut self, bytes: bytes::Bytes) -> StreamResult<()> {
        let Ok(mut state) = self.state.lock() else {
            return Err(StreamError::Closed);
        };
        state.buf.extend_from_slice(&bytes);
        loop {
            match decode_one(&state.buf) {
                Ok(Some((val, consumed))) => {
                    state.buf.drain(..consumed);
                    if let Ok(rpc) = RpcMessage::from_value(val) {
                        let is_bootstrap_done = matches!(
                            &rpc,
                            RpcMessage::Response { msgid, .. } if *msgid == state.bootstrap_id
                        );
                        let events = state
                            .bridge
                            .lock()
                            .map(|mut b| b.handle_rpc(rpc))
                            .unwrap_or_default();
                        for ev in events {
                            let _ = state.events.send(ev);
                        }
                        if is_bootstrap_done && !state.ready_sent {
                            state.ready_sent = true;
                            state.ready_flag.store(true, Ordering::Release);
                            let _ = state.events.send(NvimEvent::Ready);
                        }
                    }
                }
                Ok(None) => break,
                Err(err) => {
                    let _ = state.events.send(NvimEvent::Error(err));
                    state.buf.clear();
                    break;
                }
            }
        }
        Ok(())
    }

    fn flush(&mut self) -> StreamResult<()> {
        Ok(())
    }

    fn check_write(&mut self) -> StreamResult<usize> {
        Ok(1024 * 1024)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::Duration;

    #[test]
    fn runs_real_nvim_wasm_and_applies_vim_edits() {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let nvim_dir = manifest_dir.join("../../priv/static/nvim");
        let wasm = nvim_dir.join("nvim-opt.wasm");
        let runtime_tar = nvim_dir.join("nvim-runtime-min.tar.gz");
        if !wasm.exists() || !runtime_tar.exists() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        extract_runtime(&runtime_tar, tmp.path()).unwrap();

        let nvim = DesktopNvim::start(&wasm, tmp.path()).unwrap();
        let mut ready = false;
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        while std::time::Instant::now() < deadline {
            match nvim.recv_event(Duration::from_secs(1)) {
                Some(NvimEvent::Ready) => {
                    ready = true;
                    break;
                }
                Some(NvimEvent::Error(err)) => panic!("nvim error: {err}"),
                Some(_) => {}
                None => {}
            }
        }
        assert!(ready, "nvim-wasm did not become ready");

        // Sync an existing multi-line document from RefMD into Neovim and verify
        // it is NOT echoed back or duplicated.
        nvim.sync_text("line one\nline two\nline three", Some((0, 0)));
        let settle_deadline = std::time::Instant::now() + Duration::from_millis(500);
        while std::time::Instant::now() < settle_deadline {
            match nvim.recv_event(Duration::from_millis(100)) {
                Some(NvimEvent::BufferTextChanged(text)) => {
                    panic!("sync_text echoed back / duplicated buffer: {text:?}");
                }
                Some(NvimEvent::Error(err)) => panic!("nvim error: {err}"),
                _ => {}
            }
        }

        // Delete first line (`dd`) and substitute `two` -> `refmd`.
        nvim.send_input("dd:%s/two/refmd/g<CR>");
        let mut latest_text = String::new();
        let edit_deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < edit_deadline {
            match nvim.recv_event(Duration::from_millis(200)) {
                Some(NvimEvent::BufferTextChanged(text)) => {
                    latest_text = text;
                    if latest_text == "line refmd\nline three" {
                        break;
                    }
                }
                Some(NvimEvent::Error(err)) => panic!("nvim error: {err}"),
                Some(_) => {}
                None => {}
            }
        }
        assert_eq!(latest_text, "line refmd\nline three");
    }
}
