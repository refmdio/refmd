//! Running plugins in Wasmtime on native targets (docs/plugins.md, sections 2
//! and 7).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use wasmtime::{
    AsContextMut, Caller, Config, Engine, Extern, Linker, Memory, Module, Store, StoreLimits,
    StoreLimitsBuilder, TypedFunc,
};

mod wasi;

use crate::PluginError;
use crate::capability::Grants;
use crate::dispatch::{Dispatcher, Services};
use crate::manifest::Manifest;
use crate::wasi::{LogBuffer, LogEntry};

/// The memory limit of an instance.
pub const MEMORY_LIMIT: usize = 256 * 1024 * 1024;

/// The interval at which the runtime advances its epoch.
const TICK: Duration = Duration::from_millis(10);

/// A Wasmtime engine shared by all plugins, with a thread that advances its
/// epoch for CPU time limits.
pub struct Runtime {
    engine: Engine,
    running: Arc<AtomicBool>,
}

impl Runtime {
    pub fn new() -> Result<Self, PluginError> {
        Self::with_cache(None)
    }

    /// A runtime that keeps compiled modules in `cache`, so that a plugin is
    /// compiled once per version (technology, section 3.1).
    pub fn with_cache(cache: Option<&std::path::Path>) -> Result<Self, PluginError> {
        let mut config = Config::new();
        config.epoch_interruption(true);
        if let Some(directory) = cache {
            let mut cache_config = wasmtime::CacheConfig::new();
            cache_config.with_directory(directory);
            let cache = wasmtime::Cache::new(cache_config)
                .map_err(|error| PluginError::failed(error.to_string()))?;
            config.cache(Some(cache));
        }
        let engine =
            Engine::new(&config).map_err(|error| PluginError::failed(error.to_string()))?;
        let running = Arc::new(AtomicBool::new(true));
        let ticker = engine.weak();
        let alive = running.clone();
        std::thread::Builder::new()
            .name("refmd-plugin-epoch".into())
            .spawn(move || {
                while alive.load(Ordering::Relaxed) {
                    std::thread::sleep(TICK);
                    match ticker.upgrade() {
                        Some(engine) => engine.increment_epoch(),
                        None => break,
                    }
                }
            })
            .map_err(|error| PluginError::failed(error.to_string()))?;
        Ok(Self { engine, running })
    }

    /// Compiles a module after reading its manifest.
    pub fn load(&self, module: &[u8]) -> Result<LoadedPlugin, PluginError> {
        let manifest = Manifest::from_module(module)?;
        let module = Module::new(&self.engine, module)
            .map_err(|error| PluginError::invalid(error.to_string()))?;
        Ok(LoadedPlugin { manifest, module })
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
    }
}

/// A compiled plugin.
pub struct LoadedPlugin {
    pub manifest: Manifest,
    module: Module,
}

/// Idle wall-clock deadline for one request on desktop (matching Web's 60 s cap),
/// preventing unbounded host-call loops outside WASM CPU ticks.
const WALL_CLOCK_DEADLINE: Duration = Duration::from_secs(60);

/// Absolute wall-clock cap for a long-running request that actively reports
/// progress via `progress.set` (30 minutes, matching Web).
const MAX_PROGRESS_DEADLINE: Duration = Duration::from_secs(1800);

struct State<S> {
    services: S,
    dispatcher: Dispatcher,
    limits: StoreLimits,
    /// The CPU time left for the current request, as of `resumed`.
    budget: Duration,
    /// Per-request CPU slice limit, refreshed on `progress.set` heartbeats.
    request_limit: Duration,
    /// When the plugin last started or resumed running.
    resumed: Instant,
    /// When the current request began (hard wall-clock cap check).
    request_started: Instant,
    /// When the request started or last reported progress (idle deadline check).
    last_progress: Instant,
    /// Cumulative `refmd::call` payload bytes read in the current request.
    host_call_bytes: usize,
    /// Monotonic origin for Micro-WASI `clock_time_get(MONOTONIC)`.
    started: Instant,
    /// Bounded in-memory ring buffer capturing plugin stdout/stderr logs.
    logs: LogBuffer,
}

/// The epoch ticks that cover `time`, at least one.
fn ticks(time: Duration) -> u64 {
    (time.as_millis().div_ceil(TICK.as_millis()) as u64).max(1)
}

/// A running instance of a plugin.
pub struct Instance<S: Services + 'static> {
    store: Store<State<S>>,
    memory: Memory,
    alloc: TypedFunc<i32, i32>,
    dealloc: TypedFunc<(i32, i32), ()>,
    handle: TypedFunc<(i32, i32), i64>,
}

impl<S: Services + 'static> Instance<S> {
    /// Instantiates a plugin with the capabilities granted to it.
    pub fn new(
        runtime: &Runtime,
        plugin: &LoadedPlugin,
        grants: Grants,
        services: S,
    ) -> Result<Self, PluginError> {
        let limits = StoreLimitsBuilder::new()
            .memory_size(MEMORY_LIMIT)
            .instances(1)
            .tables(4)
            .memories(1)
            .build();
        let now = Instant::now();
        let state = State {
            services,
            dispatcher: Dispatcher::new(plugin.manifest.id.clone(), grants)
                .with_script(plugin.manifest.script.clone()),
            limits,
            budget: Duration::MAX,
            request_limit: Duration::MAX,
            resumed: now,
            request_started: now,
            last_progress: now,
            host_call_bytes: 0,
            started: now,
            logs: LogBuffer::new(),
        };
        let mut store = Store::new(&runtime.engine, state);
        store.limiter(|state| &mut state.limits);
        store.set_epoch_deadline(u64::MAX / 2);
        store.epoch_deadline_trap();

        let mut linker = Linker::new(&runtime.engine);
        wasi::add_to_linker(&mut linker)?;
        linker
            .func_wrap(
                "refmd",
                "call",
                |mut caller: Caller<'_, State<S>>,
                 pointer: i32,
                 length: i32|
                 -> wasmtime::Result<i64> {
                    // Time spent in host functions does not count against the
                    // CPU time limit (docs/plugins.md, section 7), but the
                    // whole request still has a 60 s wall-clock deadline and
                    // cumulative host-call byte quota.
                    let mut remaining = {
                        let state = caller.data();
                        if state.last_progress.elapsed() > WALL_CLOCK_DEADLINE
                            || state.request_started.elapsed() > MAX_PROGRESS_DEADLINE
                        {
                            return Err(wasmtime::Error::new(PluginError::limit(
                                "request wall-clock deadline exceeded",
                            )));
                        }
                        state.budget.saturating_sub(state.resumed.elapsed())
                    };
                    let request = read(&mut caller, pointer, length)?;
                    let is_progress = serde_json::from_slice::<Value>(&request)
                        .ok()
                        .and_then(|v| v["method"].as_str().map(|m| m == "progress.set"))
                        .unwrap_or(false);
                    let State {
                        services,
                        dispatcher,
                        ..
                    } = caller.data_mut();
                    let response = dispatcher.handle(services, &request);
                    if dispatcher.exhausted() {
                        return Err(wasmtime::Error::new(PluginError::limit(
                            "too many host calls in one request",
                        )));
                    }
                    // Restore the deadline before writing the response, which
                    // runs the plugin's allocator.
                    let state = caller.data_mut();
                    if is_progress && state.request_started.elapsed() < MAX_PROGRESS_DEADLINE {
                        state.last_progress = Instant::now();
                        state.host_call_bytes = 0;
                        remaining = state.request_limit;
                    }
                    state.budget = remaining;
                    state.resumed = Instant::now();
                    if remaining < Duration::MAX / 2 {
                        caller.as_context_mut().set_epoch_deadline(ticks(remaining));
                    }
                    write(&mut caller, &response)
                },
            )
            .map_err(|error| PluginError::failed(error.to_string()))?;
        let instance = linker
            .instantiate(&mut store, &plugin.module)
            .map_err(|error| PluginError::invalid(error.to_string()))?;
        // WASI Preview 1 reactor modules (Go `GOOS=wasip1 -buildmode=c-shared`,
        // TinyGo, C/C++ `-mexec-model=reactor`, Rust `wasm32-wasip1`) export
        // `_initialize` to initialize runtime state before any exported calls.
        if let Ok(init) = instance.get_typed_func::<(), ()>(&mut store, "_initialize") {
            let init_limit = Duration::from_secs(5);
            let now = Instant::now();
            let state = store.data_mut();
            state.budget = init_limit;
            state.request_limit = init_limit;
            state.resumed = now;
            state.request_started = now;
            state.last_progress = now;
            state.host_call_bytes = 0;
            state.logs.begin_request();
            store.set_epoch_deadline(ticks(init_limit));
            let res = init.call(&mut store, ()).map_err(trap);
            let state = store.data_mut();
            state.budget = Duration::MAX;
            state.logs.flush();
            store.set_epoch_deadline(u64::MAX / 2);
            res?;
        }
        let export = |name: &str| PluginError::invalid(format!("missing export {name}"));
        let memory = instance
            .get_memory(&mut store, "memory")
            .ok_or_else(|| export("memory"))?;
        let alloc = instance
            .get_typed_func(&mut store, "refmd_alloc")
            .map_err(|_| export("refmd_alloc"))?;
        let dealloc = instance
            .get_typed_func(&mut store, "refmd_dealloc")
            .map_err(|_| export("refmd_dealloc"))?;
        let handle = instance
            .get_typed_func(&mut store, "refmd_handle")
            .map_err(|_| export("refmd_handle"))?;
        Ok(Self {
            store,
            memory,
            alloc,
            dealloc,
            handle,
        })
    }

    /// Sends a request to the plugin within the CPU time limit, giving it the
    /// documents named in `documents`.
    pub fn request(
        &mut self,
        method: &str,
        params: Value,
        documents: Vec<String>,
        time_limit: Duration,
    ) -> Result<Value, PluginError> {
        self.store
            .data_mut()
            .dispatcher
            .begin(method, &params, documents);
        let request =
            serde_json::to_vec(&json!({ "method": method, "params": params })).expect("JSON");
        let now = Instant::now();
        let state = self.store.data_mut();
        state.budget = time_limit;
        state.request_limit = time_limit;
        state.resumed = now;
        state.request_started = now;
        state.last_progress = now;
        state.host_call_bytes = 0;
        state.logs.begin_request();
        self.store.set_epoch_deadline(ticks(time_limit));
        let result = self.call(&request, crate::dispatch::max_response_bytes(method));
        let state = self.store.data_mut();
        state.budget = Duration::MAX;
        state.logs.flush();
        self.store.set_epoch_deadline(u64::MAX / 2);
        let response = result?;
        let response: Value = serde_json::from_slice(&response)
            .map_err(|error| PluginError::invalid(error.to_string()))?;
        if let Some(result) = response.get("result") {
            return Ok(result.clone());
        }
        let error = response
            .get("error")
            .ok_or_else(|| PluginError::invalid("no result or error"))?;
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        Err(PluginError::failed(message))
    }

    fn call(&mut self, request: &[u8], max_response: usize) -> Result<Vec<u8>, PluginError> {
        let length =
            i32::try_from(request.len()).map_err(|_| PluginError::limit("request too large"))?;
        let pointer = self.alloc.call(&mut self.store, length).map_err(trap)?;
        self.memory
            .write(&mut self.store, pointer as u32 as usize, request)
            .map_err(|_| PluginError::invalid("bad allocation"))?;
        let packed = self
            .handle
            .call(&mut self.store, (pointer, length))
            .map_err(trap)?;
        let (pointer, length) = ((packed >> 32) as u32, packed as u32);
        if (length as usize) > max_response {
            let _ = self
                .dealloc
                .call(&mut self.store, (pointer as i32, length as i32));
            return Err(PluginError::limit("plugin response exceeds size limit"));
        }
        let mut response = vec![0; length as usize];
        self.memory
            .read(&self.store, pointer as usize, &mut response)
            .map_err(|_| PluginError::invalid("bad response"))?;
        self.dealloc
            .call(&mut self.store, (pointer as i32, length as i32))
            .map_err(trap)?;
        Ok(response)
    }

    /// The services of the instance.
    pub fn services(&mut self) -> &mut S {
        &mut self.store.data_mut().services
    }

    /// Drains and returns captured stdout/stderr diagnostic log lines.
    pub fn drain_logs(&mut self) -> Vec<LogEntry> {
        self.store.data_mut().logs.drain()
    }
}

fn trap(error: wasmtime::Error) -> PluginError {
    if let Some(plugin_error) = error.downcast_ref::<PluginError>() {
        return plugin_error.clone();
    }
    match error.downcast_ref::<wasmtime::Trap>() {
        Some(wasmtime::Trap::Interrupt) => PluginError::limit("CPU time limit"),
        _ => PluginError::failed(format!("{error:#}")),
    }
}

fn read<S>(
    caller: &mut Caller<'_, State<S>>,
    pointer: i32,
    length: i32,
) -> wasmtime::Result<Vec<u8>> {
    let len = length as u32 as usize;
    if len > crate::dispatch::MAX_BULK_MESSAGE_BYTES {
        return Err(wasmtime::Error::new(PluginError::limit(
            "host call payload exceeds size limit",
        )));
    }
    let next_total = caller.data().host_call_bytes.saturating_add(len);
    if next_total > crate::dispatch::MAX_HOST_CALL_BYTES_PER_REQUEST {
        return Err(wasmtime::Error::new(PluginError::limit(
            "cumulative host call payload exceeds request limit",
        )));
    }
    let Some(Extern::Memory(memory)) = caller.get_export("memory") else {
        return Err(wasmtime::Error::msg("no memory"));
    };
    let base = pointer as u32 as usize;
    if len > crate::dispatch::MAX_VIEW_MESSAGE_BYTES {
        let mut prefix = [0u8; 256];
        let mut suffix = [0u8; 256];
        memory.read(&*caller, base, &mut prefix)?;
        memory.read(&*caller, base + len - suffix.len(), &mut suffix)?;
        if !crate::dispatch::host_call_slice_allows_bulk(&prefix)
            && !crate::dispatch::host_call_slice_allows_bulk(&suffix)
        {
            return Err(wasmtime::Error::new(PluginError::limit(
                "host call payload exceeds size limit",
            )));
        }
    }
    caller.data_mut().host_call_bytes = next_total;
    let mut bytes = vec![0; len];
    memory.read(&*caller, base, &mut bytes)?;
    Ok(bytes)
}

fn write<S>(caller: &mut Caller<'_, State<S>>, bytes: &[u8]) -> wasmtime::Result<i64> {
    let Some(Extern::Func(alloc)) = caller.get_export("refmd_alloc") else {
        return Err(wasmtime::Error::msg("no allocator"));
    };
    let alloc = alloc.typed::<i32, i32>(&*caller)?;
    let pointer = alloc.call(&mut *caller, bytes.len() as i32)?;
    let Some(Extern::Memory(memory)) = caller.get_export("memory") else {
        return Err(wasmtime::Error::msg("no memory"));
    };
    memory.write(&mut *caller, pointer as u32 as usize, bytes)?;
    Ok((i64::from(pointer as u32) << 32) | bytes.len() as i64)
}

#[cfg(test)]
mod tests;
