//! Dedicated browser Web Worker that fetches and caches the pinned
//! `nvim-opt.wasm` binary and `nvim-runtime-min.tar.gz`, mounts the runtime in
//! an in-memory WASI virtual filesystem, and runs Neovim with MessagePack-RPC
//! bridged over a `SharedArrayBuffer` stdin ring and `postMessage` stdout.

#[cfg(not(target_arch = "wasm32"))]
fn main() {}

#[cfg(target_arch = "wasm32")]
fn main() {
    wasm::start();
}

#[cfg(target_arch = "wasm32")]
mod wasm {
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::rc::Rc;

    use js_sys::{
        Array, ArrayBuffer, Atomics, Function, Int32Array, Object, Reflect, SharedArrayBuffer,
        Uint8Array, WebAssembly,
    };
    use refmd_nvim_worker::vfs::{Vfs, join_path};
    use wasm_bindgen::prelude::*;
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_futures::{JsFuture, spawn_local};
    use web_sys::{DedicatedWorkerGlobalScope, MessageEvent, Response};

    #[wasm_bindgen(
        inline_js = "export function wrap_path_open(f) { return function(d,_,p,l,o,_r1,_r2,_ff,out) { return f(d,p,l,o,out); }; }"
    )]
    extern "C" {
        fn wrap_path_open(f: &JsValue) -> JsValue;
    }

    const DEFAULT_CACHE_NAME: &str = "refmd-nvim-v0.1.2";
    const MANIFEST_URL: &str = "/nvim/manifest.json";
    const WASM_URL: &str = "/nvim/nvim-opt.wasm";
    const RUNTIME_URL: &str = "/nvim/nvim-runtime-min.tar.gz";

    // WASI preview1 errno constants.
    const ESUCCESS: i32 = 0;
    const EAGAIN: i32 = 6;
    const EBADF: i32 = 8;
    const EEXIST: i32 = 20;
    const EFAULT: i32 = 21;
    const EINVAL: i32 = 28;
    const EISDIR: i32 = 31;
    const ENOENT: i32 = 44;
    const ENOTDIR: i32 = 54;

    const FILETYPE_CHARACTER_DEVICE: u8 = 2;
    const FILETYPE_DIRECTORY: u8 = 3;
    const FILETYPE_REGULAR_FILE: u8 = 4;

    // SharedArrayBuffer layout:
    // bytes 0..4  : head (i32, consumer read index)
    // bytes 4..8  : tail (i32, producer write index)
    // bytes 8..12 : closed (i32, 0 = open, 1 = closed)
    // bytes 12..16: wait_slot (i32, used for Atomics.wait timer sleeps)
    // bytes 16..  : ring buffer bytes
    const RING_HEADER: usize = 16;

    enum OpenFd {
        Dir { path: String },
        File { path: String, pos: usize },
    }

    struct WasiState {
        memory: Option<WebAssembly::Memory>,
        vfs: Vfs,
        fds: BTreeMap<i32, OpenFd>,
        next_fd: i32,
        ring_ctrl: Int32Array,
        ring_data: Uint8Array,
        ring_cap: usize,
        args: Vec<Vec<u8>>,
        env: Vec<Vec<u8>>,
        scope: DedicatedWorkerGlobalScope,
    }

    impl WasiState {
        fn new(
            vfs: Vfs,
            sab: SharedArrayBuffer,
            scope: DedicatedWorkerGlobalScope,
            init_lua: Option<String>,
        ) -> Self {
            let mut vfs = vfs;
            let mut has_init = false;
            if let Some(code) = init_lua
                && !code.trim().is_empty()
            {
                vfs.write_file("home/.config/nvim/init.lua", code.into_bytes());
                has_init = true;
            }
            let ring_ctrl = Int32Array::new(&sab);
            let total_len = sab.byte_length() as usize;
            let ring_cap = total_len.saturating_sub(RING_HEADER);
            let ring_data = Uint8Array::new_with_byte_offset_and_length(
                &sab,
                RING_HEADER as u32,
                ring_cap as u32,
            );
            let mut fds = BTreeMap::new();
            fds.insert(
                3,
                OpenFd::Dir {
                    path: String::new(),
                },
            );
            let mut raw_args = vec!["nvim", "--headless", "--embed", "-i", "NONE", "-n"];
            if has_init {
                raw_args.extend(["-u", "/nvim/home/.config/nvim/init.lua"]);
            } else {
                raw_args.extend(["-u", "NORC"]);
            }
            let args = raw_args
                .into_iter()
                .map(|s| {
                    let mut b = s.as_bytes().to_vec();
                    b.push(0);
                    b
                })
                .collect();
            let env = [
                "VIMRUNTIME=/nvim/runtime",
                "HOME=/nvim/home",
                "PWD=/nvim",
                "XDG_CONFIG_HOME=/nvim/home/.config",
                "XDG_DATA_HOME=/nvim/home/.local/share",
                "XDG_STATE_HOME=/nvim/home/.local/state",
                "TMPDIR=/nvim/tmp",
                "COLUMNS=120",
                "LINES=40",
            ]
            .into_iter()
            .map(|s| {
                let mut b = s.as_bytes().to_vec();
                b.push(0);
                b
            })
            .collect();

            Self {
                memory: None,
                vfs,
                fds,
                next_fd: 4,
                ring_ctrl,
                ring_data,
                ring_cap,
                args,
                env,
                scope,
            }
        }

        fn mem_view(&self) -> Option<Uint8Array> {
            let mem = self.memory.as_ref()?;
            let buf = mem.buffer();
            Some(Uint8Array::new(&buf))
        }

        fn read_bytes(&self, ptr: u32, len: u32) -> Option<Vec<u8>> {
            let view = self.mem_view()?;
            let mut out = vec![0u8; len as usize];
            view.subarray(ptr, ptr.checked_add(len)?).copy_to(&mut out);
            Some(out)
        }

        fn write_bytes(&self, ptr: u32, bytes: &[u8]) -> bool {
            let Some(view) = self.mem_view() else {
                return false;
            };
            let Some(end) = ptr.checked_add(bytes.len() as u32) else {
                return false;
            };
            view.subarray(ptr, end).copy_from(bytes);
            true
        }

        fn read_u32(&self, ptr: u32) -> Option<u32> {
            let b = self.read_bytes(ptr, 4)?;
            Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        }

        fn write_u32(&self, ptr: u32, val: u32) -> bool {
            self.write_bytes(ptr, &val.to_le_bytes())
        }

        fn write_u64(&self, ptr: u32, val: u64) -> bool {
            self.write_bytes(ptr, &val.to_le_bytes())
        }

        fn read_stdin(&self, max_len: usize) -> Result<Vec<u8>, i32> {
            if self.ring_cap == 0 {
                return Err(EAGAIN);
            }
            let head = Atomics::load(&self.ring_ctrl, 0).unwrap_or(0) as usize;
            let tail = Atomics::load(&self.ring_ctrl, 1).unwrap_or(0) as usize;
            if head == tail {
                let closed = Atomics::load(&self.ring_ctrl, 2).unwrap_or(0);
                return if closed != 0 {
                    Ok(Vec::new())
                } else {
                    Err(EAGAIN)
                };
            }
            let avail = if tail >= head {
                tail - head
            } else {
                self.ring_cap - head + tail
            };
            let take = avail.min(max_len);
            let mut out = vec![0u8; take];
            let first = take.min(self.ring_cap - head);
            self.ring_data
                .subarray(head as u32, (head + first) as u32)
                .copy_to(&mut out[..first]);
            if take > first {
                let rem = take - first;
                self.ring_data
                    .subarray(0, rem as u32)
                    .copy_to(&mut out[first..]);
            }
            let new_head = (head + take) % self.ring_cap;
            let _ = Atomics::store(&self.ring_ctrl, 0, new_head as i32);
            Ok(out)
        }

        fn post_rpc(&self, bytes: &[u8]) {
            let msg = Object::new();
            let arr = Uint8Array::from(bytes);
            let _ = Reflect::set(&msg, &"type".into(), &"rpc".into());
            let _ = Reflect::set(&msg, &"data".into(), &arr);
            let _ = self.scope.post_message(&msg);
        }
    }

    pub fn start() {
        let scope: DedicatedWorkerGlobalScope = js_sys::global().unchecked_into();
        let scope_for_msg = scope.clone();
        let on_message = Closure::<dyn FnMut(MessageEvent)>::new(move |event: MessageEvent| {
            let data = event.data();
            let kind = Reflect::get(&data, &"type".into())
                .ok()
                .and_then(|v| v.as_string());
            if kind.as_deref() == Some("boot") {
                let Ok(sab_val) = Reflect::get(&data, &"sab".into()) else {
                    return;
                };
                let Ok(sab) = sab_val.dyn_into::<SharedArrayBuffer>() else {
                    post_error(&scope_for_msg, "SharedArrayBuffer is not available");
                    return;
                };
                let init_lua = Reflect::get(&data, &"initLua".into())
                    .ok()
                    .and_then(|v| v.as_string());
                let scope_async = scope_for_msg.clone();
                spawn_local(async move {
                    if let Err(err) = boot(scope_async.clone(), sab, init_lua).await {
                        post_error(&scope_async, &err);
                    }
                });
            }
        });
        scope.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
        on_message.forget();

        let ready = Object::new();
        let _ = Reflect::set(&ready, &"type".into(), &"worker_ready".into());
        let _ = scope.post_message(&ready);
    }

    fn post_error(scope: &DedicatedWorkerGlobalScope, message: &str) {
        let msg = Object::new();
        let _ = Reflect::set(&msg, &"type".into(), &"error".into());
        let _ = Reflect::set(&msg, &"message".into(), &JsValue::from_str(message));
        let _ = scope.post_message(&msg);
    }

    async fn resolve_cache_name(scope: &DedicatedWorkerGlobalScope) -> String {
        let Ok(resp_val) = JsFuture::from(scope.fetch_with_str(MANIFEST_URL)).await else {
            return DEFAULT_CACHE_NAME.to_owned();
        };
        let resp: Response = resp_val.unchecked_into();
        if !resp.ok() {
            return DEFAULT_CACHE_NAME.to_owned();
        }
        let Ok(text_promise) = resp.text() else {
            return DEFAULT_CACHE_NAME.to_owned();
        };
        let Ok(text_val) = JsFuture::from(text_promise).await else {
            return DEFAULT_CACHE_NAME.to_owned();
        };
        let Some(text) = text_val.as_string() else {
            return DEFAULT_CACHE_NAME.to_owned();
        };
        let Ok(parsed) = js_sys::JSON::parse(&text) else {
            return DEFAULT_CACHE_NAME.to_owned();
        };
        match Reflect::get(&parsed, &"version".into())
            .ok()
            .and_then(|v| v.as_string())
            .filter(|v| !v.is_empty())
        {
            Some(version) => format!("refmd-nvim-{version}"),
            None => DEFAULT_CACHE_NAME.to_owned(),
        }
    }

    async fn fetch_cached(
        scope: &DedicatedWorkerGlobalScope,
        cache_name: &str,
        url: &str,
    ) -> Result<Vec<u8>, String> {
        let caches = scope.caches().map_err(|e| format!("{e:?}"))?;
        let cache: web_sys::Cache = JsFuture::from(caches.open(cache_name))
            .await
            .map_err(|e| format!("{e:?}"))?
            .unchecked_into();
        let cached = JsFuture::from(cache.match_with_str(url))
            .await
            .map_err(|e| format!("{e:?}"))?;
        let response: Response = if !cached.is_undefined() && !cached.is_null() {
            cached.unchecked_into()
        } else {
            let fetched: Response = JsFuture::from(scope.fetch_with_str(url))
                .await
                .map_err(|e| format!("fetch {url}: {e:?}"))?
                .unchecked_into();
            if !fetched.ok() {
                return Err(format!("fetch {url} returned {}", fetched.status()));
            }
            if let Ok(cloned) = fetched.clone() {
                let _ = JsFuture::from(cache.put_with_str(url, &cloned)).await;
            }
            fetched
        };
        let buf: ArrayBuffer =
            JsFuture::from(response.array_buffer().map_err(|e| format!("{e:?}"))?)
                .await
                .map_err(|e| format!("{e:?}"))?
                .unchecked_into();
        Ok(Uint8Array::new(&buf).to_vec())
    }

    async fn boot(
        scope: DedicatedWorkerGlobalScope,
        sab: SharedArrayBuffer,
        init_lua: Option<String>,
    ) -> Result<(), String> {
        let cache_name = resolve_cache_name(&scope).await;
        let wasm_bytes = fetch_cached(&scope, &cache_name, WASM_URL).await?;
        let runtime_bytes = fetch_cached(&scope, &cache_name, RUNTIME_URL).await?;

        let mut vfs = Vfs::new();
        vfs.unpack_tar_gz(&runtime_bytes)?;
        drop(runtime_bytes);

        let state = Rc::new(RefCell::new(WasiState::new(
            vfs,
            sab,
            scope.clone(),
            init_lua,
        )));
        let imports = build_imports(state.clone());

        let instantiated = JsFuture::from(WebAssembly::instantiate_buffer(&wasm_bytes, &imports))
            .await
            .map_err(|e| format!("instantiate nvim.wasm: {e:?}"))?;
        drop(wasm_bytes);
        let instance: WebAssembly::Instance = Reflect::get(&instantiated, &"instance".into())
            .map_err(|e| format!("{e:?}"))?
            .unchecked_into();
        let exports = instance.exports();
        let memory: WebAssembly::Memory = Reflect::get(&exports, &"memory".into())
            .map_err(|e| format!("{e:?}"))?
            .unchecked_into();
        state.borrow_mut().memory = Some(memory);

        let start: Function = Reflect::get(&exports, &"_start".into())
            .map_err(|e| format!("{e:?}"))?
            .unchecked_into();
        // `_start` runs Neovim's event loop until stdin closes or `:q`.
        let _ = start.call0(&JsValue::UNDEFINED);
        Ok(())
    }

    fn set_fn(obj: &Object, name: &str, closure: Closure<dyn FnMut() -> i32>) {
        let _ = Reflect::set(obj, &name.into(), closure.as_ref());
        closure.forget();
    }

    fn build_imports(state: Rc<RefCell<WasiState>>) -> Object {
        let imports = Object::new();
        let env = Object::new();
        let wasi = Object::new();

        // env shims
        {
            let f = Closure::<dyn FnMut(i32, i32) -> i32>::new(|_, _| 0);
            let _ = Reflect::set(&env, &"flock".into(), f.as_ref());
            f.forget();
        }
        set_fn(&env, "getpid", Closure::new(|| 1));
        {
            let f = Closure::<dyn FnMut(i32, i32) -> i32>::new(|_, _| 0);
            let _ = Reflect::set(&env, &"uv_utf16_length_as_wtf8".into(), f.as_ref());
            f.forget();
        }
        {
            let f = Closure::<dyn FnMut() -> i64>::new(|| 0);
            let _ = Reflect::set(&env, &"clock".into(), f.as_ref());
            f.forget();
        }

        // args_sizes_get
        {
            let s = state.clone();
            let f = Closure::<dyn FnMut(u32, u32) -> i32>::new(move |argc_p, argv_buf_p| {
                let st = s.borrow();
                let count = st.args.len() as u32;
                let total: u32 = st.args.iter().map(|a| a.len() as u32).sum();
                if st.write_u32(argc_p, count) && st.write_u32(argv_buf_p, total) {
                    ESUCCESS
                } else {
                    EFAULT
                }
            });
            let _ = Reflect::set(&wasi, &"args_sizes_get".into(), f.as_ref());
            f.forget();
        }
        // args_get
        {
            let s = state.clone();
            let f = Closure::<dyn FnMut(u32, u32) -> i32>::new(move |argv_p, mut buf_p| {
                let st = s.borrow();
                for (i, arg) in st.args.iter().enumerate() {
                    if !st.write_u32(argv_p + (i as u32) * 4, buf_p) || !st.write_bytes(buf_p, arg)
                    {
                        return EFAULT;
                    }
                    buf_p += arg.len() as u32;
                }
                ESUCCESS
            });
            let _ = Reflect::set(&wasi, &"args_get".into(), f.as_ref());
            f.forget();
        }
        // environ_sizes_get
        {
            let s = state.clone();
            let f = Closure::<dyn FnMut(u32, u32) -> i32>::new(move |cnt_p, buf_p| {
                let st = s.borrow();
                let count = st.env.len() as u32;
                let total: u32 = st.env.iter().map(|e| e.len() as u32).sum();
                if st.write_u32(cnt_p, count) && st.write_u32(buf_p, total) {
                    ESUCCESS
                } else {
                    EFAULT
                }
            });
            let _ = Reflect::set(&wasi, &"environ_sizes_get".into(), f.as_ref());
            f.forget();
        }
        // environ_get
        {
            let s = state.clone();
            let f = Closure::<dyn FnMut(u32, u32) -> i32>::new(move |env_p, mut buf_p| {
                let st = s.borrow();
                for (i, item) in st.env.iter().enumerate() {
                    if !st.write_u32(env_p + (i as u32) * 4, buf_p) || !st.write_bytes(buf_p, item)
                    {
                        return EFAULT;
                    }
                    buf_p += item.len() as u32;
                }
                ESUCCESS
            });
            let _ = Reflect::set(&wasi, &"environ_get".into(), f.as_ref());
            f.forget();
        }
        // clock_time_get
        {
            let s = state.clone();
            let f = Closure::<dyn FnMut(i32, i64, u32) -> i32>::new(move |_, _, out_p| {
                let ns = (js_sys::Date::now() * 1_000_000.0) as u64;
                if s.borrow().write_u64(out_p, ns) {
                    ESUCCESS
                } else {
                    EFAULT
                }
            });
            let _ = Reflect::set(&wasi, &"clock_time_get".into(), f.as_ref());
            f.forget();
        }
        // random_get
        {
            let s = state.clone();
            let f = Closure::<dyn FnMut(u32, u32) -> i32>::new(move |ptr, len| {
                let mut bytes = vec![0u8; len as usize];
                for (i, b) in bytes.iter_mut().enumerate() {
                    *b = ((js_sys::Math::random() * 256.0) as u8).wrapping_add(i as u8);
                }
                if s.borrow().write_bytes(ptr, &bytes) {
                    ESUCCESS
                } else {
                    EFAULT
                }
            });
            let _ = Reflect::set(&wasi, &"random_get".into(), f.as_ref());
            f.forget();
        }
        // proc_exit
        {
            let f = Closure::<dyn FnMut(i32)>::new(|code| {
                wasm_bindgen::throw_str(&format!("nvim exited with code {code}"));
            });
            let _ = Reflect::set(&wasi, &"proc_exit".into(), f.as_ref());
            f.forget();
        }
        // poll_oneoff
        {
            let s = state.clone();
            let f = Closure::<dyn FnMut(u32, u32, u32, u32) -> i32>::new(
                move |subs_p, ev_p, nsubs, nev_p| {
                    let st = s.borrow();
                    if nsubs == 0 {
                        return EINVAL;
                    }
                    // Sleep briefly using Atomics.wait when a clock subscription is present.
                    let mut sleep_ms = 1.0f64;
                    for i in 0..nsubs {
                        let base = subs_p + i * 48;
                        let Some(tag_b) = st.read_bytes(base + 8, 1) else {
                            return EFAULT;
                        };
                        if tag_b[0] == 0
                            && let Some(t_b) = st.read_bytes(base + 24, 8)
                        {
                            let ns = u64::from_le_bytes([
                                t_b[0], t_b[1], t_b[2], t_b[3], t_b[4], t_b[5], t_b[6], t_b[7],
                            ]);
                            sleep_ms = ((ns as f64) / 1_000_000.0).clamp(0.5, 50.0);
                        }
                        if let Some(ud) = st.read_bytes(base, 8) {
                            st.write_bytes(ev_p + i * 32, &ud);
                            st.write_bytes(ev_p + i * 32 + 8, &[0u8; 24]);
                            st.write_bytes(ev_p + i * 32 + 10, &[tag_b[0]]);
                        }
                    }
                    let wake_seq = Atomics::load(&st.ring_ctrl, 3).unwrap_or(0);
                    let head = Atomics::load(&st.ring_ctrl, 0).unwrap_or(0);
                    let tail = Atomics::load(&st.ring_ctrl, 1).unwrap_or(0);
                    let closed = Atomics::load(&st.ring_ctrl, 2).unwrap_or(0);
                    if head == tail && closed == 0 {
                        let _ = Atomics::wait_with_timeout(&st.ring_ctrl, 3, wake_seq, sleep_ms);
                    }
                    st.write_u32(nev_p, nsubs);
                    ESUCCESS
                },
            );
            let _ = Reflect::set(&wasi, &"poll_oneoff".into(), f.as_ref());
            f.forget();
        }
        // fd_prestat_get
        {
            let s = state.clone();
            let f = Closure::<dyn FnMut(i32, u32) -> i32>::new(move |fd, buf_p| {
                if fd != 3 {
                    return EBADF;
                }
                let st = s.borrow();
                st.write_u32(buf_p, 0); // PREOPENTYPE_DIR
                st.write_u32(buf_p + 4, 5); // "/nvim".len()
                ESUCCESS
            });
            let _ = Reflect::set(&wasi, &"fd_prestat_get".into(), f.as_ref());
            f.forget();
        }
        // fd_prestat_dir_name
        {
            let s = state.clone();
            let f = Closure::<dyn FnMut(i32, u32, u32) -> i32>::new(move |fd, path_p, len| {
                if fd != 3 {
                    return EBADF;
                }
                let name = b"/nvim";
                let take = (len as usize).min(name.len());
                if s.borrow().write_bytes(path_p, &name[..take]) {
                    ESUCCESS
                } else {
                    EFAULT
                }
            });
            let _ = Reflect::set(&wasi, &"fd_prestat_dir_name".into(), f.as_ref());
            f.forget();
        }
        // fd_fdstat_get
        {
            let s = state.clone();
            let f = Closure::<dyn FnMut(i32, u32) -> i32>::new(move |fd, buf_p| {
                let st = s.borrow();
                let ftype = if fd <= 2 {
                    FILETYPE_CHARACTER_DEVICE
                } else {
                    match st.fds.get(&fd) {
                        Some(OpenFd::Dir { .. }) => FILETYPE_DIRECTORY,
                        Some(OpenFd::File { .. }) => FILETYPE_REGULAR_FILE,
                        None => return EBADF,
                    }
                };
                let mut stat = [0u8; 24];
                stat[0] = ftype;
                stat[8..16].copy_from_slice(&u64::MAX.to_le_bytes());
                stat[16..24].copy_from_slice(&u64::MAX.to_le_bytes());
                if st.write_bytes(buf_p, &stat) {
                    ESUCCESS
                } else {
                    EFAULT
                }
            });
            let _ = Reflect::set(&wasi, &"fd_fdstat_get".into(), f.as_ref());
            f.forget();
        }
        // fd_filestat_get
        {
            let s = state.clone();
            let f = Closure::<dyn FnMut(i32, u32) -> i32>::new(move |fd, buf_p| {
                let st = s.borrow();
                let (ftype, size) = if fd <= 2 {
                    (FILETYPE_CHARACTER_DEVICE, 0u64)
                } else {
                    match st.fds.get(&fd) {
                        Some(OpenFd::Dir { .. }) => (FILETYPE_DIRECTORY, 0),
                        Some(OpenFd::File { path, .. }) => (
                            FILETYPE_REGULAR_FILE,
                            st.vfs.file_len(path).unwrap_or(0) as u64,
                        ),
                        None => return EBADF,
                    }
                };
                let mut stat = [0u8; 64];
                stat[16] = ftype;
                stat[24..32].copy_from_slice(&1u64.to_le_bytes());
                stat[32..40].copy_from_slice(&size.to_le_bytes());
                if st.write_bytes(buf_p, &stat) {
                    ESUCCESS
                } else {
                    EFAULT
                }
            });
            let _ = Reflect::set(&wasi, &"fd_filestat_get".into(), f.as_ref());
            f.forget();
        }
        // fd_filestat_set_size
        {
            let s = state.clone();
            let f = Closure::<dyn FnMut(i32, u64) -> i32>::new(move |fd, size| {
                let mut st = s.borrow_mut();
                let path = match st.fds.get(&fd) {
                    Some(OpenFd::File { path, .. }) => path.clone(),
                    _ => return EBADF,
                };
                if let Some(data) = st.vfs.file_mut(&path) {
                    data.resize(size as usize, 0);
                    ESUCCESS
                } else {
                    ENOENT
                }
            });
            let _ = Reflect::set(&wasi, &"fd_filestat_set_size".into(), f.as_ref());
            f.forget();
        }
        // fd_read
        {
            let s = state.clone();
            let f = Closure::<dyn FnMut(i32, u32, u32, u32) -> i32>::new(
                move |fd, iovs, iovs_len, nread_p| {
                    let mut st = s.borrow_mut();
                    let mut slices = Vec::new();
                    let mut cap = 0usize;
                    for i in 0..iovs_len {
                        let Some(ptr) = st.read_u32(iovs + i * 8) else {
                            return EFAULT;
                        };
                        let Some(len) = st.read_u32(iovs + i * 8 + 4) else {
                            return EFAULT;
                        };
                        if len > 0 {
                            slices.push((ptr, len as usize));
                            cap += len as usize;
                        }
                    }
                    let data = if fd == 0 {
                        match st.read_stdin(cap) {
                            Ok(bytes) => bytes,
                            Err(errno) => return errno,
                        }
                    } else {
                        let (path, pos) = match st.fds.get(&fd) {
                            Some(OpenFd::File { path, pos }) => (path.clone(), *pos),
                            Some(OpenFd::Dir { .. }) => return EISDIR,
                            None => return EBADF,
                        };
                        let chunk = match st.vfs.read_file(&path) {
                            Some(all) if pos < all.len() => {
                                let end = (pos + cap).min(all.len());
                                all[pos..end].to_vec()
                            }
                            _ => Vec::new(),
                        };
                        if let Some(OpenFd::File { pos: p, .. }) = st.fds.get_mut(&fd) {
                            *p += chunk.len();
                        }
                        chunk
                    };
                    let mut written = 0usize;
                    for (ptr, len) in slices {
                        if written >= data.len() {
                            break;
                        }
                        let take = len.min(data.len() - written);
                        st.write_bytes(ptr, &data[written..written + take]);
                        written += take;
                    }
                    st.write_u32(nread_p, written as u32);
                    ESUCCESS
                },
            );
            let _ = Reflect::set(&wasi, &"fd_read".into(), f.as_ref());
            f.forget();
        }
        // fd_pread
        {
            let s = state.clone();
            let f = Closure::<dyn FnMut(i32, u32, u32, u64, u32) -> i32>::new(
                move |fd, iovs, iovs_len, offset, nread_p| {
                    let st = s.borrow();
                    let path = match st.fds.get(&fd) {
                        Some(OpenFd::File { path, .. }) => path.clone(),
                        _ => return EBADF,
                    };
                    let all = st.vfs.read_file(&path).unwrap_or(&[]);
                    let mut pos = offset as usize;
                    let mut total = 0usize;
                    for i in 0..iovs_len {
                        let Some(ptr) = st.read_u32(iovs + i * 8) else {
                            return EFAULT;
                        };
                        let Some(len) = st.read_u32(iovs + i * 8 + 4) else {
                            return EFAULT;
                        };
                        if pos >= all.len() {
                            break;
                        }
                        let take = (len as usize).min(all.len() - pos);
                        st.write_bytes(ptr, &all[pos..pos + take]);
                        pos += take;
                        total += take;
                    }
                    st.write_u32(nread_p, total as u32);
                    ESUCCESS
                },
            );
            let _ = Reflect::set(&wasi, &"fd_pread".into(), f.as_ref());
            f.forget();
        }
        // fd_write
        {
            let s = state.clone();
            let f = Closure::<dyn FnMut(i32, u32, u32, u32) -> i32>::new(
                move |fd, iovs, iovs_len, nwritten_p| {
                    let mut st = s.borrow_mut();
                    let mut buf = Vec::new();
                    for i in 0..iovs_len {
                        let Some(ptr) = st.read_u32(iovs + i * 8) else {
                            return EFAULT;
                        };
                        let Some(len) = st.read_u32(iovs + i * 8 + 4) else {
                            return EFAULT;
                        };
                        if len > 0 {
                            let Some(chunk) = st.read_bytes(ptr, len) else {
                                return EFAULT;
                            };
                            buf.extend_from_slice(&chunk);
                        }
                    }
                    if fd == 1 {
                        if !buf.is_empty() {
                            st.post_rpc(&buf);
                        }
                    } else if fd == 2 {
                        // Discard stderr in production worker.
                    } else {
                        let (path, pos) = match st.fds.get(&fd) {
                            Some(OpenFd::File { path, pos }) => (path.clone(), *pos),
                            _ => return EBADF,
                        };
                        if let Some(file) = st.vfs.file_mut(&path) {
                            let end = pos + buf.len();
                            if end > file.len() {
                                file.resize(end, 0);
                            }
                            file[pos..end].copy_from_slice(&buf);
                        } else {
                            st.vfs.write_file(&path, buf.clone());
                        }
                        if let Some(OpenFd::File { pos: p, .. }) = st.fds.get_mut(&fd) {
                            *p += buf.len();
                        }
                    }
                    st.write_u32(nwritten_p, buf.len() as u32);
                    ESUCCESS
                },
            );
            let _ = Reflect::set(&wasi, &"fd_write".into(), f.as_ref());
            f.forget();
        }
        // fd_pwrite
        {
            let s = state.clone();
            let f = Closure::<dyn FnMut(i32, u32, u32, u64, u32) -> i32>::new(
                move |fd, iovs, iovs_len, offset, nwritten_p| {
                    let mut st = s.borrow_mut();
                    let path = match st.fds.get(&fd) {
                        Some(OpenFd::File { path, .. }) => path.clone(),
                        _ => return EBADF,
                    };
                    let mut buf = Vec::new();
                    for i in 0..iovs_len {
                        let Some(ptr) = st.read_u32(iovs + i * 8) else {
                            return EFAULT;
                        };
                        let Some(len) = st.read_u32(iovs + i * 8 + 4) else {
                            return EFAULT;
                        };
                        if len > 0
                            && let Some(chunk) = st.read_bytes(ptr, len)
                        {
                            buf.extend_from_slice(&chunk);
                        }
                    }
                    let pos = offset as usize;
                    if let Some(file) = st.vfs.file_mut(&path) {
                        let end = pos + buf.len();
                        if end > file.len() {
                            file.resize(end, 0);
                        }
                        file[pos..end].copy_from_slice(&buf);
                    }
                    st.write_u32(nwritten_p, buf.len() as u32);
                    ESUCCESS
                },
            );
            let _ = Reflect::set(&wasi, &"fd_pwrite".into(), f.as_ref());
            f.forget();
        }
        // fd_seek
        {
            let s = state.clone();
            let f = Closure::<dyn FnMut(i32, i64, i32, u32) -> i32>::new(
                move |fd, offset: i64, whence, newoffset_p| {
                    let mut st = s.borrow_mut();
                    let (path, cur) = match st.fds.get(&fd) {
                        Some(OpenFd::File { path, pos }) => (path.clone(), *pos as i64),
                        _ => return EBADF,
                    };
                    let len = st.vfs.file_len(&path).unwrap_or(0) as i64;
                    let base: i64 = match whence {
                        0 => 0,
                        1 => cur,
                        2 => len,
                        _ => return EINVAL,
                    };
                    let next = (base + offset).max(0i64) as usize;
                    if let Some(OpenFd::File { pos, .. }) = st.fds.get_mut(&fd) {
                        *pos = next;
                    }
                    st.write_u64(newoffset_p, next as u64);
                    ESUCCESS
                },
            );
            let _ = Reflect::set(&wasi, &"fd_seek".into(), f.as_ref());
            f.forget();
        }
        // fd_tell
        {
            let s = state.clone();
            let f = Closure::<dyn FnMut(i32, u32) -> i32>::new(move |fd, out_p| {
                let st = s.borrow();
                let pos = match st.fds.get(&fd) {
                    Some(OpenFd::File { pos, .. }) => *pos as u64,
                    _ => return EBADF,
                };
                st.write_u64(out_p, pos);
                ESUCCESS
            });
            let _ = Reflect::set(&wasi, &"fd_tell".into(), f.as_ref());
            f.forget();
        }
        // fd_close
        {
            let s = state.clone();
            let f = Closure::<dyn FnMut(i32) -> i32>::new(move |fd| {
                if fd <= 3 {
                    return ESUCCESS;
                }
                if s.borrow_mut().fds.remove(&fd).is_some() {
                    ESUCCESS
                } else {
                    EBADF
                }
            });
            let _ = Reflect::set(&wasi, &"fd_close".into(), f.as_ref());
            f.forget();
        }
        // fd_sync
        {
            let f = Closure::<dyn FnMut(i32) -> i32>::new(|_| ESUCCESS);
            let _ = Reflect::set(&wasi, &"fd_sync".into(), f.as_ref());
            f.forget();
        }
        // fd_renumber
        {
            let s = state.clone();
            let f = Closure::<dyn FnMut(i32, i32) -> i32>::new(move |from, to| {
                let mut st = s.borrow_mut();
                if let Some(entry) = st.fds.remove(&from) {
                    st.fds.insert(to, entry);
                    ESUCCESS
                } else {
                    EBADF
                }
            });
            let _ = Reflect::set(&wasi, &"fd_renumber".into(), f.as_ref());
            f.forget();
        }
        // fd_readdir
        {
            let s = state.clone();
            let f = Closure::<dyn FnMut(i32, u32, u32, u64, u32) -> i32>::new(
                move |fd, buf_p, buf_len, cookie, used_p| {
                    let st = s.borrow();
                    let dir = match st.fds.get(&fd) {
                        Some(OpenFd::Dir { path }) => path.clone(),
                        _ => return ENOTDIR,
                    };
                    let entries = st.vfs.list_dir(&dir);
                    let mut written = 0usize;
                    let max = buf_len as usize;
                    for (idx, (name, is_dir)) in entries.into_iter().enumerate() {
                        let next_cookie = (idx + 1) as u64;
                        if (idx as u64) < cookie {
                            continue;
                        }
                        let name_bytes = name.as_bytes();
                        let mut rec = Vec::with_capacity(24 + name_bytes.len());
                        rec.extend_from_slice(&next_cookie.to_le_bytes());
                        rec.extend_from_slice(&((idx + 10) as u64).to_le_bytes());
                        rec.extend_from_slice(&(name_bytes.len() as u32).to_le_bytes());
                        rec.push(if is_dir {
                            FILETYPE_DIRECTORY
                        } else {
                            FILETYPE_REGULAR_FILE
                        });
                        rec.extend_from_slice(&[0u8; 3]);
                        rec.extend_from_slice(name_bytes);
                        let take = rec.len().min(max - written);
                        st.write_bytes(buf_p + written as u32, &rec[..take]);
                        written += take;
                        if written >= max {
                            break;
                        }
                    }
                    st.write_u32(used_p, written as u32);
                    ESUCCESS
                },
            );
            let _ = Reflect::set(&wasi, &"fd_readdir".into(), f.as_ref());
            f.forget();
        }
        // path_open (9 WASI args -> 5-arg Rust closure via thin JS adapter since
        // wasm-bindgen Closure supports up to 8 parameters)
        {
            let s = state.clone();
            let inner = Closure::<dyn FnMut(i32, u32, u32, i32, u32) -> i32>::new(
                move |dirfd, path_p, path_len, oflags, out_fd_p| {
                    let mut st = s.borrow_mut();
                    let base = match st.fds.get(&dirfd) {
                        Some(OpenFd::Dir { path }) => path.clone(),
                        _ => return EBADF,
                    };
                    let Some(raw) = st.read_bytes(path_p, path_len) else {
                        return EFAULT;
                    };
                    let rel = String::from_utf8_lossy(&raw);
                    let full = join_path(&base, &rel);
                    let creat = (oflags & 1) != 0;
                    let want_dir = (oflags & 2) != 0;
                    let excl = (oflags & 4) != 0;
                    let trunc = (oflags & 8) != 0;

                    if st.vfs.is_dir(&full) {
                        let fd = st.next_fd;
                        st.next_fd += 1;
                        st.fds.insert(fd, OpenFd::Dir { path: full });
                        st.write_u32(out_fd_p, fd as u32);
                        return ESUCCESS;
                    }
                    if want_dir {
                        return ENOENT;
                    }
                    if st.vfs.is_file(&full) {
                        if creat && excl {
                            return EEXIST;
                        }
                        if trunc && let Some(file) = st.vfs.file_mut(&full) {
                            file.clear();
                        }
                        let fd = st.next_fd;
                        st.next_fd += 1;
                        st.fds.insert(fd, OpenFd::File { path: full, pos: 0 });
                        st.write_u32(out_fd_p, fd as u32);
                        return ESUCCESS;
                    }
                    if creat {
                        st.vfs.write_file(&full, Vec::new());
                        let fd = st.next_fd;
                        st.next_fd += 1;
                        st.fds.insert(fd, OpenFd::File { path: full, pos: 0 });
                        st.write_u32(out_fd_p, fd as u32);
                        return ESUCCESS;
                    }
                    ENOENT
                },
            );
            let wrapped = wrap_path_open(inner.as_ref());
            let _ = Reflect::set(&wasi, &"path_open".into(), &wrapped);
            inner.forget();
        }
        // path_filestat_get
        {
            let s = state.clone();
            let f = Closure::<dyn FnMut(i32, i32, u32, u32, u32) -> i32>::new(
                move |dirfd, _flags, path_p, path_len, buf_p| {
                    let st = s.borrow();
                    let base = match st.fds.get(&dirfd) {
                        Some(OpenFd::Dir { path }) => path.clone(),
                        _ => return EBADF,
                    };
                    let Some(raw) = st.read_bytes(path_p, path_len) else {
                        return EFAULT;
                    };
                    let full = join_path(&base, &String::from_utf8_lossy(&raw));
                    let (ftype, size) = if st.vfs.is_dir(&full) {
                        (FILETYPE_DIRECTORY, 0u64)
                    } else if let Some(len) = st.vfs.file_len(&full) {
                        (FILETYPE_REGULAR_FILE, len as u64)
                    } else {
                        return ENOENT;
                    };
                    let mut stat = [0u8; 64];
                    stat[16] = ftype;
                    stat[24..32].copy_from_slice(&1u64.to_le_bytes());
                    stat[32..40].copy_from_slice(&size.to_le_bytes());
                    st.write_bytes(buf_p, &stat);
                    ESUCCESS
                },
            );
            let _ = Reflect::set(&wasi, &"path_filestat_get".into(), f.as_ref());
            f.forget();
        }
        // path_create_directory
        {
            let s = state.clone();
            let f = Closure::<dyn FnMut(i32, u32, u32) -> i32>::new(move |dirfd, path_p, len| {
                let mut st = s.borrow_mut();
                let base = match st.fds.get(&dirfd) {
                    Some(OpenFd::Dir { path }) => path.clone(),
                    _ => return EBADF,
                };
                let Some(raw) = st.read_bytes(path_p, len) else {
                    return EFAULT;
                };
                let full = join_path(&base, &String::from_utf8_lossy(&raw));
                st.vfs.mkdir_all(&full);
                ESUCCESS
            });
            let _ = Reflect::set(&wasi, &"path_create_directory".into(), f.as_ref());
            f.forget();
        }
        // path_remove_directory
        {
            let s = state.clone();
            let f = Closure::<dyn FnMut(i32, u32, u32) -> i32>::new(move |dirfd, path_p, len| {
                let mut st = s.borrow_mut();
                let base = match st.fds.get(&dirfd) {
                    Some(OpenFd::Dir { path }) => path.clone(),
                    _ => return EBADF,
                };
                let Some(raw) = st.read_bytes(path_p, len) else {
                    return EFAULT;
                };
                let full = join_path(&base, &String::from_utf8_lossy(&raw));
                if st.vfs.remove_dir(&full) {
                    ESUCCESS
                } else {
                    ENOENT
                }
            });
            let _ = Reflect::set(&wasi, &"path_remove_directory".into(), f.as_ref());
            f.forget();
        }
        // path_unlink_file
        {
            let s = state.clone();
            let f = Closure::<dyn FnMut(i32, u32, u32) -> i32>::new(move |dirfd, path_p, len| {
                let mut st = s.borrow_mut();
                let base = match st.fds.get(&dirfd) {
                    Some(OpenFd::Dir { path }) => path.clone(),
                    _ => return EBADF,
                };
                let Some(raw) = st.read_bytes(path_p, len) else {
                    return EFAULT;
                };
                let full = join_path(&base, &String::from_utf8_lossy(&raw));
                if st.vfs.remove_file(&full) {
                    ESUCCESS
                } else {
                    ENOENT
                }
            });
            let _ = Reflect::set(&wasi, &"path_unlink_file".into(), f.as_ref());
            f.forget();
        }
        // path_rename
        {
            let s = state.clone();
            let f = Closure::<dyn FnMut(i32, u32, u32, i32, u32, u32) -> i32>::new(
                move |old_fd, old_p, old_len, new_fd, new_p, new_len| {
                    let mut st = s.borrow_mut();
                    let old_base = match st.fds.get(&old_fd) {
                        Some(OpenFd::Dir { path }) => path.clone(),
                        _ => return EBADF,
                    };
                    let new_base = match st.fds.get(&new_fd) {
                        Some(OpenFd::Dir { path }) => path.clone(),
                        _ => return EBADF,
                    };
                    let (Some(old_b), Some(new_b)) =
                        (st.read_bytes(old_p, old_len), st.read_bytes(new_p, new_len))
                    else {
                        return EFAULT;
                    };
                    let old_full = join_path(&old_base, &String::from_utf8_lossy(&old_b));
                    let new_full = join_path(&new_base, &String::from_utf8_lossy(&new_b));
                    if st.vfs.rename(&old_full, &new_full) {
                        ESUCCESS
                    } else {
                        ENOENT
                    }
                },
            );
            let _ = Reflect::set(&wasi, &"path_rename".into(), f.as_ref());
            f.forget();
        }

        let _ = Reflect::set(&imports, &"env".into(), &env);
        let _ = Reflect::set(&imports, &"wasi_snapshot_preview1".into(), &wasi);
        let _ = Array::new(); // keep Array used if needed
        imports
    }
}
