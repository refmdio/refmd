//! Native Wasmtime WASI runner for embedded Neovim (`nvim-opt.wasm`),
//! including pinned asset caching, SHA-256 verification, `.tar.gz` runtime
//! extraction, non-blocking stdin queueing, and inline MessagePack-RPC stdout
//! decoding.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use wasmtime::{Caller, Config, Engine, Linker, Module, Store};
use wasmtime_wasi::cli::{IsTerminal, StdoutStream};
use wasmtime_wasi::p1::{self, WasiP1Ctx};
use wasmtime_wasi::p2::{OutputStream, Pollable, StreamError, StreamResult};
use wasmtime_wasi::{FsPerms, WasiCtxBuilder};

use crate::msgpack::decode_nvim_rpc_one;
use crate::protocol::RpcMessage;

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
const WASI_ERRNO_INVAL: i32 = 28;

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
/// downloading (via `fetch`) and SHA-256 verifying them from `server_origin`
/// (or the pinned upstream release) into `root` if missing.
pub fn ensure_assets<F>(
    server_origin: Option<&str>,
    root: &Path,
    mut fetch: F,
) -> Result<PathBuf, String>
where
    F: FnMut(&str) -> Result<Vec<u8>, String>,
{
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
            match download_verified(&url, expected_sha256, &mut fetch) {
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

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn download_verified<F>(
    initial_url: &str,
    expected_sha256: &str,
    fetch: &mut F,
) -> Result<Vec<u8>, String>
where
    F: FnMut(&str) -> Result<Vec<u8>, String>,
{
    let body = fetch(initial_url)?;
    let actual = sha256_hex(&body);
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

/// Handle to a running native Wasmtime WASI Neovim process.
pub struct NvimWasiProcess {
    stdin: Arc<StdinQueue>,
}

impl Drop for NvimWasiProcess {
    fn drop(&mut self) {
        self.stdin.close();
    }
}

impl NvimWasiProcess {
    /// Spawns `nvim-opt.wasm` with `runtime_root` preopened at `/nvim`,
    /// pre-queuing `initial_frames` on stdin and invoking `on_message` for
    /// every decoded MessagePack-RPC message (or fatal/decode error) emitted
    /// by Neovim.
    pub fn spawn<F>(
        wasm_path: &Path,
        runtime_root: &Path,
        initial_frames: Vec<Vec<u8>>,
        on_message: F,
    ) -> Result<Self, String>
    where
        F: FnMut(Result<RpcMessage, String>) + Send + 'static,
    {
        if !wasm_path.is_file() {
            return Err(format!("Neovim binary not found: {}", wasm_path.display()));
        }
        let wasm_path = wasm_path.to_path_buf();
        let root = runtime_root.to_path_buf();
        let stdin = Arc::new(StdinQueue::new());
        for frame in initial_frames {
            stdin.push(&frame);
        }

        let callback: RpcCallback = Arc::new(Mutex::new(Box::new(on_message)));
        let stdout_sink = RpcStdoutSink::new(callback.clone());
        let stdin_for_guest = stdin.clone();

        std::thread::Builder::new()
            .name("refmd-nvim-wasi".into())
            .spawn(move || {
                if let Err(err) = run_wasi(&wasm_path, &root, stdin_for_guest, stdout_sink)
                    && let Ok(mut cb) = callback.lock()
                {
                    cb(Err(err));
                }
            })
            .map_err(|e| e.to_string())?;

        Ok(Self { stdin })
    }

    /// Appends raw MessagePack-RPC bytes to Neovim's stdin queue and wakes
    /// `poll_oneoff` immediately.
    pub fn push_stdin(&self, bytes: &[u8]) {
        self.stdin.push(bytes);
    }

    /// Returns a cloneable sender handle for writing to Neovim's stdin from
    /// callbacks (e.g. replying to synchronous requests).
    pub fn stdin_handle(&self) -> StdinHandle {
        StdinHandle {
            stdin: self.stdin.clone(),
        }
    }
}

/// Cloneable handle for pushing bytes into a running [`NvimWasiProcess`]'s
/// stdin queue.
#[derive(Clone)]
pub struct StdinHandle {
    stdin: Arc<StdinQueue>,
}

impl StdinHandle {
    pub fn push(&self, bytes: &[u8]) {
        self.stdin.push(bytes);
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

type RpcCallback = Arc<Mutex<Box<dyn FnMut(Result<RpcMessage, String>) + Send>>>;

/// Zero-buffering WASI stdout sink that decodes MessagePack-RPC frames inline.
#[derive(Clone)]
struct RpcStdoutSink {
    buf: Arc<Mutex<Vec<u8>>>,
    callback: RpcCallback,
}

impl RpcStdoutSink {
    fn new(callback: RpcCallback) -> Self {
        Self {
            buf: Arc::new(Mutex::new(Vec::new())),
            callback,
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
        let Ok(mut buf) = self.buf.lock() else {
            return Err(StreamError::Closed);
        };
        buf.extend_from_slice(&bytes);
        let mut offset = 0usize;
        loop {
            match decode_nvim_rpc_one(&buf[offset..]) {
                Ok(Some((maybe_val, consumed))) => {
                    offset += consumed;
                    if let Some(val) = maybe_val
                        && let Ok(rpc) = RpcMessage::from_value(val)
                        && let Ok(mut cb) = self.callback.lock()
                    {
                        cb(Ok(rpc));
                    }
                }
                Ok(None) => break,
                Err(err) => {
                    if let Ok(mut cb) = self.callback.lock() {
                        cb(Err(err));
                    }
                    buf.clear();
                    offset = 0;
                    break;
                }
            }
        }
        if offset > 0 {
            buf.drain(..offset);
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
