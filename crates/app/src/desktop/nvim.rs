//! Desktop Neovim WASI runner: executes the pinned `nvim-opt.wasm` binary in
//! Wasmtime (`wasmtime-wasi` preview1) on a background thread and bridges
//! MessagePack-RPC directly over in-memory WASI streams to
//! [`crate::shared::nvim::NvimBridge`].

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use flate2::read::GzDecoder;
use wasmtime::{Caller, Config, Engine, Linker, Module, Store};
use wasmtime_wasi::cli::{IsTerminal, StdoutStream};
use wasmtime_wasi::p1::{self, WasiP1Ctx};
use wasmtime_wasi::p2::{OutputStream, Pollable, StreamError, StreamResult};
use wasmtime_wasi::{FsPerms, WasiCtxBuilder};

use crate::shared::nvim::msgpack::decode_nvim_rpc_one;
use crate::shared::nvim::protocol::{self, BOOTSTRAP_LUA, RpcMessage};
use crate::shared::nvim::{NvimBridge, NvimConfig, NvimEvent};

/// Pinned `MuNeNiCK/nvim-wasm` release version and asset digests.
pub const NVIM_WASM_VERSION: &str = "v0.1.2";
pub const NVIM_WASM_SHA256: &str =
    "fa960dc69fccfbcde08e37b13dd366e8864601a0b4f14fba4258331df3616861";
pub const NVIM_RUNTIME_SHA256: &str =
    "30e09412f01ea6c4c58d7520ded7a829cf03099ba7ec97b7829888593f62ee88";

/// WASI `errno::again` (EAGAIN), expected by `libuv-wasi` when stdin has no
/// bytes queued yet.
const WASI_ERRNO_AGAIN: i32 = 6;
const WASI_ERRNO_FAULT: i32 = 21;

/// Base URL for pinned upstream `nvim-wasm` release assets (fallback when the
/// connected RefMD server does not serve `/nvim/`).
const UPSTREAM_RELEASE_BASE: &str = "https://github.com/MuNeNiCK/nvim-wasm/releases/download";

/// Returns the platform cache root for Neovim WASI assets.
pub fn cache_root(home: &Path) -> PathBuf {
    #[cfg(target_os = "windows")]
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".cache"));
    #[cfg(not(target_os = "windows"))]
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".cache"));
    base.join("refmd").join("nvim").join(NVIM_WASM_VERSION)
}

/// Ensures `nvim-opt.wasm` and `nvim-runtime-min.tar.gz` are present locally,
/// downloading and SHA-256 verifying them from `server_origin` (or the pinned
/// upstream release) into `root` if missing.
pub fn ensure_assets(server_origin: Option<&str>, root: &Path) -> Result<PathBuf, String> {
    let candidates = [PathBuf::from("priv/static/nvim"), root.to_path_buf()];
    if let Some(dir) = candidates
        .into_iter()
        .find(|d| d.join("nvim-opt.wasm").exists() && d.join("nvim-runtime-min.tar.gz").exists())
    {
        return Ok(dir);
    }
    std::fs::create_dir_all(root).map_err(|e| e.to_string())?;
    for (file, expected_sha256) in [
        ("nvim-opt.wasm", NVIM_WASM_SHA256),
        ("nvim-runtime-min.tar.gz", NVIM_RUNTIME_SHA256),
    ] {
        let dest = root.join(file);
        if dest.exists() {
            continue;
        }
        let mut urls = Vec::new();
        if let Some(origin) = server_origin {
            let trimmed = origin.trim_end_matches('/');
            if trimmed.starts_with("https://")
                || trimmed.starts_with("http://localhost")
                || trimmed.starts_with("http://127.0.0.1")
            {
                urls.push(format!("{trimmed}/nvim/{file}"));
            }
        }
        urls.push(format!(
            "{UPSTREAM_RELEASE_BASE}/{NVIM_WASM_VERSION}/{file}"
        ));
        let mut last_error = String::new();
        let mut downloaded = None;
        for url in urls {
            match download_verified(&url, expected_sha256) {
                Ok(bytes) => {
                    downloaded = Some(bytes);
                    break;
                }
                Err(error) => {
                    last_error = format!("{url}: {error}");
                }
            }
        }
        let bytes = downloaded
            .ok_or_else(|| format!("Failed to download Neovim asset ({file}): {last_error}"))?;
        let partial = dest.with_extension("partial");
        std::fs::write(&partial, &bytes).map_err(|e| e.to_string())?;
        std::fs::rename(&partial, &dest).map_err(|e| e.to_string())?;
    }
    Ok(root.to_path_buf())
}

fn download_verified(initial_url: &str, expected_sha256: &str) -> Result<Vec<u8>, String> {
    let body = refmd_engine::session::http::fetch_https_bytes(
        initial_url,
        "application/octet-stream",
        concat!("RefMD/", env!("CARGO_PKG_VERSION")),
    )?;
    let actual = crate::shared::text::sha256_hex(&body);
    if actual != expected_sha256 {
        return Err(format!(
            "SHA-256 mismatch (expected {expected_sha256}, got {actual})"
        ));
    }
    Ok(body)
}

/// Extracts `nvim-runtime-min.tar.gz` into `root` (`root/runtime/...`,
/// `root/home/...`, `root/tmp/`) if not already extracted.
pub fn extract_runtime(archive_path: &Path, root: &Path) -> Result<(), String> {
    let marker = root.join(".extracted-v0.1.2");
    if !marker.exists() {
        std::fs::create_dir_all(root.join("home/.config/nvim")).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(root.join("home/.local/share")).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(root.join("home/.local/state/nvim")).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(root.join("tmp")).map_err(|e| e.to_string())?;

        let file = std::fs::File::open(archive_path).map_err(|e| e.to_string())?;
        let decoder = GzDecoder::new(file);
        let mut archive = tar::Archive::new(decoder);
        archive.unpack(root).map_err(|e| e.to_string())?;
        std::fs::write(&marker, b"ok").map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Handle to a running Neovim WASI instance on desktop.
pub struct DesktopNvim {
    stdin: Arc<StdinQueue>,
    bridge: Arc<Mutex<NvimBridge>>,
    events_rx: std::sync::mpsc::Receiver<NvimEvent>,
    ready: Arc<AtomicBool>,
    wakers: Arc<Mutex<Vec<futures::channel::mpsc::UnboundedSender<()>>>>,
}

impl Drop for DesktopNvim {
    fn drop(&mut self) {
        self.stdin.close();
    }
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
        if !wasm_path.is_file() {
            return Err(format!("Neovim binary not found: {}", wasm_path.display()));
        }
        let wasm_path = wasm_path.to_path_buf();
        let stdin = Arc::new(StdinQueue::new());
        let (events_tx, events_rx) = std::sync::mpsc::channel::<NvimEvent>();
        let bridge = Arc::new(Mutex::new(NvimBridge::new()));

        let bootstrap_id;
        // Queue initial RPC bootstrap frames before guest starts reading.
        {
            let mut b = bridge.lock().map_err(|_| "bridge lock poisoned")?;
            let id1 = b.next_id();
            let id2 = b.next_id();
            stdin.push(&protocol::encode_ui_attach(id1, 120, 40));
            stdin.push(&protocol::encode_exec_lua(id2, BOOTSTRAP_LUA, Vec::new()));
            if !config.is_empty() {
                let id3 = b.next_id();
                bootstrap_id = id3;
                let plugins = config.flattened_modules();
                stdin.push(&protocol::encode_load_user_config(
                    id3,
                    &config.init_lua,
                    &plugins,
                ));
            } else {
                bootstrap_id = id2;
            }
        }

        let stdin_for_guest = stdin.clone();
        let ready = Arc::new(AtomicBool::new(false));
        let wakers: Arc<Mutex<Vec<futures::channel::mpsc::UnboundedSender<()>>>> =
            Arc::new(Mutex::new(Vec::new()));
        let stdout_sink = RpcStdoutSink::new(
            stdin.clone(),
            bridge.clone(),
            events_tx.clone(),
            bootstrap_id,
            ready.clone(),
            wakers.clone(),
        );
        let root = runtime_root.to_path_buf();
        let events_for_guest = events_tx;
        let wakers_for_guest = wakers.clone();

        std::thread::Builder::new()
            .name("refmd-nvim-wasi".into())
            .spawn(move || {
                if let Err(err) = run_wasi(&wasm_path, &root, stdin_for_guest, stdout_sink) {
                    let _ = events_for_guest.send(NvimEvent::Error(err));
                    if let Ok(mut list) = wakers_for_guest.lock() {
                        list.retain(|tx| tx.unbounded_send(()).is_ok());
                    }
                }
            })
            .map_err(|e| e.to_string())?;

        Ok(Self {
            stdin,
            bridge,
            events_rx,
            ready,
            wakers,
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

    fn switch_document(&self, doc_key: &str, text: &str, cursor: Option<(usize, usize)>) {
        if let Ok(mut bridge) = self.bridge.lock()
            && let Some(frame) = bridge.push_switch_document(doc_key, text, cursor)
        {
            self.stdin.push(&frame);
        }
    }

    fn sync_text_and_input(&self, text: &str, cursor: Option<(usize, usize)>, keys: &str) {
        if let Ok(mut bridge) = self.bridge.lock()
            && let Some(frame) = bridge.push_document_text_with_input(text, cursor, Some(keys))
        {
            self.stdin.push(&frame);
        }
    }

    fn set_cursor(&self, line: usize, col: usize) {
        if let Ok(mut bridge) = self.bridge.lock() {
            let frame = bridge.push_cursor(line, col);
            self.stdin.push(&frame);
        }
    }

    fn set_clipboard(&self, text: &str, keys: Option<&str>) {
        if let Ok(mut bridge) = self.bridge.lock() {
            let frame = bridge.push_clipboard(text, keys);
            self.stdin.push(&frame);
        }
    }

    fn respond_display_motion(&self, msgid: u64, target: Option<(usize, usize)>) {
        let frame = NvimBridge::encode_display_motion_response(msgid, target);
        self.stdin.push(&frame);
    }

    fn set_viewport(&self, cols: u64, rows: u64, has_display_lines: bool) {
        if let Ok(mut bridge) = self.bridge.lock()
            && let Some(frame) = bridge.push_viewport(cols, rows, has_display_lines)
        {
            self.stdin.push(&frame);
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

struct NvimHost {
    wasi: WasiP1Ctx,
    stdin: Arc<StdinQueue>,
}

#[derive(Clone, Eq, Hash, PartialEq)]
struct CompiledKey {
    path: PathBuf,
    len: u64,
    modified: Option<SystemTime>,
}

/// Returns a cached `(Engine, Module)` for `wasm_path`, compiling it once per
/// process (and using the on-disk Wasmtime cache across runs).
fn compiled_module(wasm_path: &Path, runtime_root: &Path) -> Result<(Engine, Module), String> {
    static CACHE: OnceLock<Mutex<HashMap<CompiledKey, (Engine, Module)>>> = OnceLock::new();
    let canonical = std::fs::canonicalize(wasm_path).unwrap_or_else(|_| wasm_path.to_path_buf());
    let meta = std::fs::metadata(&canonical).map_err(|e| e.to_string())?;
    let key = CompiledKey {
        path: canonical.clone(),
        len: meta.len(),
        modified: meta.modified().ok(),
    };
    let map = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(pair) = guard.get(&key) {
        return Ok(pair.clone());
    }
    let wasm_bytes = std::fs::read(&canonical).map_err(|e| e.to_string())?;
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
    let module = Module::new(&engine, &wasm_bytes).map_err(|e| format!("{e:#}"))?;
    guard.insert(key, (engine.clone(), module.clone()));
    Ok((engine, module))
}

fn run_wasi(
    wasm_path: &Path,
    runtime_root: &Path,
    stdin: Arc<StdinQueue>,
    stdout: RpcStdoutSink,
) -> Result<(), String> {
    let (engine, module) = compiled_module(wasm_path, runtime_root)?;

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

    // Intercept `poll_oneoff` so libuv-wasi wakes immediately on `StdinQueue::push`
    // via Condvar instead of sleeping until each clock subscription expires.
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "poll_oneoff",
            |mut caller: Caller<'_, NvimHost>,
             subs_ptr: i32,
             events_ptr: i32,
             nsubs: i32,
             nevents_ptr: i32|
             -> i32 {
                poll_oneoff_with_stdin(&mut caller, subs_ptr, events_ptr, nsubs, nevents_ptr)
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
    let mut total_cap: usize = 0;
    let mut slices: Vec<(usize, usize)> = Vec::with_capacity(iovs_len.max(0) as usize);
    for i in 0..iovs_len.max(0) {
        let mut hdr = [0u8; 8];
        let base = (iovs as usize) + (i as usize) * 8;
        if mem.read(&*caller, base, &mut hdr).is_err() {
            return WASI_ERRNO_FAULT;
        }
        let ptr = u32::from_le_bytes(hdr[0..4].try_into().unwrap()) as usize;
        let len = u32::from_le_bytes(hdr[4..8].try_into().unwrap()) as usize;
        slices.push((ptr, len));
        total_cap = total_cap.saturating_add(len);
    }

    let data = match caller.data().stdin.try_pop(total_cap) {
        StdinRead::Data(bytes) => bytes,
        StdinRead::WouldBlock => return WASI_ERRNO_AGAIN,
        StdinRead::Eof => Vec::new(),
    };

    let mut written = 0usize;
    for (ptr, len) in slices {
        if written >= data.len() {
            break;
        }
        let chunk = (data.len() - written).min(len);
        if mem
            .write(&mut *caller, ptr, &data[written..written + chunk])
            .is_err()
        {
            return WASI_ERRNO_FAULT;
        }
        written += chunk;
    }
    let _ = mem.write(
        &mut *caller,
        nread_ptr as usize,
        &(written as u32).to_le_bytes(),
    );
    0
}

const WASI_ERRNO_INVAL: i32 = 28;

fn poll_oneoff_with_stdin(
    caller: &mut Caller<'_, NvimHost>,
    subs_ptr: i32,
    events_ptr: i32,
    nsubs: i32,
    nevents_ptr: i32,
) -> i32 {
    if nsubs <= 0 {
        return WASI_ERRNO_INVAL;
    }
    let Some(mem) = caller.get_export("memory").and_then(|e| e.into_memory()) else {
        return WASI_ERRNO_FAULT;
    };
    let mut sleep_ns: u64 = 1_000_000;
    let count = nsubs as usize;
    for i in 0..count {
        let base = (subs_ptr as usize) + i * 48;
        let mut sub = [0u8; 48];
        if mem.read(&*caller, base, &mut sub).is_err() {
            return WASI_ERRNO_FAULT;
        }
        let tag = sub[8];
        if tag == 0 {
            let timeout_ns = u64::from_le_bytes(sub[24..32].try_into().unwrap());
            sleep_ns = timeout_ns.clamp(500_000, 50_000_000);
        }
        let mut event = [0u8; 32];
        event[0..8].copy_from_slice(&sub[0..8]);
        event[10] = tag;
        let ev_base = (events_ptr as usize) + i * 32;
        if mem.write(&mut *caller, ev_base, &event).is_err() {
            return WASI_ERRNO_FAULT;
        }
    }
    caller
        .data()
        .stdin
        .wait_for_data(Duration::from_nanos(sleep_ns));
    let _ = mem.write(
        &mut *caller,
        nevents_ptr as usize,
        &(count as u32).to_le_bytes(),
    );
    0
}

enum StdinRead {
    Data(Vec<u8>),
    WouldBlock,
    Eof,
}

/// Thread-safe byte queue feeding non-blocking WASI stdin with immediate
/// Condvar wakeups for `poll_oneoff`.
struct StdinQueue {
    state: Mutex<(VecDeque<u8>, bool)>,
    wake: Condvar,
}

impl StdinQueue {
    fn new() -> Self {
        Self {
            state: Mutex::new((VecDeque::new(), false)),
            wake: Condvar::new(),
        }
    }

    fn push(&self, bytes: &[u8]) {
        if let Ok(mut guard) = self.state.lock()
            && !guard.1
        {
            guard.0.extend(bytes);
            self.wake.notify_all();
        }
    }

    fn wait_for_data(&self, timeout: Duration) {
        let Ok(guard) = self.state.lock() else {
            return;
        };
        if !guard.0.is_empty() || guard.1 {
            return;
        }
        let _ = self.wake.wait_timeout(guard, timeout);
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
            self.wake.notify_all();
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
    stdin: Arc<StdinQueue>,
    bridge: Arc<Mutex<NvimBridge>>,
    events: std::sync::mpsc::Sender<NvimEvent>,
    wakers: Arc<Mutex<Vec<futures::channel::mpsc::UnboundedSender<()>>>>,
}

impl RpcStdoutSink {
    fn new(
        stdin: Arc<StdinQueue>,
        bridge: Arc<Mutex<NvimBridge>>,
        events: std::sync::mpsc::Sender<NvimEvent>,
        bootstrap_id: u64,
        ready_flag: Arc<AtomicBool>,
        wakers: Arc<Mutex<Vec<futures::channel::mpsc::UnboundedSender<()>>>>,
    ) -> Self {
        Self {
            state: Arc::new(Mutex::new(StdoutState {
                buf: Vec::new(),
                bootstrap_id,
                ready_sent: false,
                ready_flag,
                stdin,
                bridge,
                events,
                wakers,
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
        let mut emitted = false;
        let mut offset = 0usize;
        loop {
            match decode_nvim_rpc_one(&state.buf[offset..]) {
                Ok(Some((maybe_val, consumed))) => {
                    offset += consumed;
                    if let Some(val) = maybe_val
                        && let Ok(rpc) = RpcMessage::from_value(val)
                    {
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
                            let display_motion_msgid = match &ev {
                                NvimEvent::DisplayMotionRequest(req) => Some(req.msgid),
                                _ => None,
                            };
                            if state.events.send(ev).is_err() {
                                if let Some(msgid) = display_motion_msgid {
                                    let frame =
                                        NvimBridge::encode_display_motion_response(msgid, None);
                                    state.stdin.push(&frame);
                                }
                                continue;
                            }
                            emitted = true;
                        }
                        if is_bootstrap_done && !state.ready_sent {
                            state.ready_sent = true;
                            state.ready_flag.store(true, Ordering::Release);
                            emitted = true;
                            let _ = state.events.send(NvimEvent::Ready);
                        }
                    }
                }
                Ok(None) => break,
                Err(err) => {
                    emitted = true;
                    let _ = state.events.send(NvimEvent::Error(err));
                    state.buf.clear();
                    offset = 0;
                    break;
                }
            }
        }
        if offset > 0 {
            state.buf.drain(..offset);
        }
        if emitted && let Ok(mut list) = state.wakers.lock() {
            list.retain(|tx| tx.unbounded_send(()).is_ok());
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
#[path = "nvim_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "nvim_editor_tests.rs"]
mod editor_tests;

#[cfg(test)]
#[path = "nvim_rendered_tests.rs"]
mod rendered_tests;
