//! The web client's plugin worker (docs/plugins.md, sections 2 and 7): one
//! dedicated worker per plugin runs its module with the browser's
//! WebAssembly engine. Host functions are checked by the same [`Dispatcher`]
//! as on the desktop. The current time and network requests are answered in
//! the worker; the other host functions are performed by the page, which the
//! worker waits for on a shared buffer, since a plugin's call returns only
//! with its answer.
//!
//! The worker says `{kind: "loaded"}` once it listens; messages sent before
//! then may be lost.
//!
//! Messages from the page:
//! - `{kind: "start", plugin, grants, module, channel}`: instantiates the
//!   module, already limited by [`crate::browser::limit_memory`], with the
//!   granted capabilities; `channel` is the shared buffer of host answers.
//!   Answered with `{kind: "ready"}` or `{kind: "failed", message}`.
//! - `{kind: "request", id, request, documents}`: sends an encoded request to
//!   the plugin, giving it `documents`. Answered with
//!   `{kind: "response", id, response}`, an encoded response, or
//!   `{kind: "crashed", id, message}` when the instance trapped.
//!
//! Messages to the page during a request:
//! - `{kind: "host", call}`: a host call for the page, whose encoded response
//!   the page writes to the channel; `{kind: "more"}` asks for the next part
//!   of a long one.
//! - `{kind: "paused"}` and `{kind: "resumed"}` around each host call the page
//!   performs and each network request, whose time does not count against
//!   the plugin's CPU time limit. The current time, answered at once in the
//!   worker, counts. A request may make
//!   [`crate::dispatch::MAX_CALLS_PER_REQUEST`] host calls, and pausing ones
//!   only within [`crate::browser::REQUEST_DEADLINE`]; past either, the
//!   instance traps and the page discards the worker.
//!
//! The channel holds a header of three 32-bit integers, the state (0 while
//! the worker waits, 1 when a part is ready), the response's whole length,
//! and the part's length, followed by [`CHANNEL_DATA`] bytes of data.

use std::cell::RefCell;

use js_sys::{Array, BigInt, Function, Int32Array, Object, Reflect, Uint8Array, WebAssembly};
use serde_json::{Value, json};
use wasm_bindgen::prelude::*;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{
    DedicatedWorkerGlobalScope, MessageEvent, XmlHttpRequest, XmlHttpRequestResponseType,
};

use crate::PluginError;
use crate::capability::{Capability, Grants};
use crate::dispatch::{Dispatcher, Services};
use crate::wasi::{
    CLOCK_QUANTUM_NS, LogBuffer, MAX_IOVS, MAX_RANDOM_BYTES, clock, errno, quantize_ns,
    stdio_fdstat_bytes,
};

use crate::browser::HostBudget;
pub use crate::browser::{CHANNEL_DATA, CHANNEL_HEADER};

struct Exports {
    memory: WebAssembly::Memory,
    alloc: Function,
    dealloc: Function,
    handle: Function,
}

struct State {
    dispatcher: Dispatcher,
    services: WorkerServices,
    exports: Option<Exports>,
    started_ms: f64,
    host_call_bytes: usize,
    logs: LogBuffer,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn scope() -> DedicatedWorkerGlobalScope {
    js_sys::global().unchecked_into()
}

fn post(fields: &[(&str, JsValue)]) {
    let message = Object::new();
    for (name, value) in fields {
        let _ = Reflect::set(&message, &JsValue::from_str(name), value);
    }
    let _ = scope().post_message(&message);
}

fn field(object: &JsValue, name: &str) -> JsValue {
    Reflect::get(object, &JsValue::from_str(name)).unwrap_or(JsValue::UNDEFINED)
}

/// Starts the worker: it waits for the page's messages.
pub fn start() -> Result<(), JsValue> {
    let handler = Closure::<dyn FnMut(MessageEvent)>::new(|event: MessageEvent| {
        let data = event.data();
        match field(&data, "kind").as_string().as_deref() {
            Some("start") => wasm_bindgen_futures::spawn_local(async move {
                match instantiate(&data).await {
                    Ok(()) => post(&[("kind", "ready".into())]),
                    Err(error) => post(&[
                        ("kind", "failed".into()),
                        ("message", error.to_string().into()),
                    ]),
                }
            }),
            Some("request") => request(&data),
            _ => {}
        }
    });
    scope().set_onmessage(Some(handler.as_ref().unchecked_ref()));
    handler.forget();
    post(&[("kind", "loaded".into())]);
    Ok(())
}

async fn instantiate(data: &JsValue) -> Result<(), PluginError> {
    let plugin = field(data, "plugin")
        .as_string()
        .ok_or_else(|| PluginError::invalid("no plugin"))?;
    let grants = Grants(
        Array::from(&field(data, "grants"))
            .iter()
            .filter_map(|grant| grant.as_string())
            .filter_map(|grant| Capability::try_from(grant).ok())
            .collect(),
    );
    let module = Uint8Array::new(&field(data, "module")).to_vec();
    let script = crate::manifest::Manifest::from_module(&module)
        .ok()
        .and_then(|manifest| manifest.script);
    let channel = Channel::new(&field(data, "channel"))?;
    let origin = scope().location().origin();
    STATE.with(|state| {
        *state.borrow_mut() = Some(State {
            dispatcher: Dispatcher::new(plugin, grants).with_script(script),
            services: WorkerServices {
                channel,
                origin,
                budget: HostBudget::default(),
                exhausted: None,
            },
            exports: None,
            started_ms: js_sys::Date::now(),
            host_call_bytes: 0,
            logs: LogBuffer::new(),
        });
    });

    let call = Closure::<dyn FnMut(i32, i32) -> i64>::new(host_call);
    let host = Object::new();
    Reflect::set(&host, &"call".into(), call.as_ref()).map_err(js_error)?;
    let imports = Object::new();
    Reflect::set(&imports, &"refmd".into(), &host).map_err(js_error)?;
    let wasi = build_wasi_imports()?;
    Reflect::set(&imports, &"wasi_snapshot_preview1".into(), &wasi).map_err(js_error)?;
    // The closure lives as long as the worker, which runs one instance.
    call.forget();
    let result =
        wasm_bindgen_futures::JsFuture::from(WebAssembly::instantiate_buffer(&module, &imports))
            .await
            .map_err(|error| PluginError::invalid(describe(&error)))?;
    let instance: WebAssembly::Instance = field(&result, "instance").unchecked_into();
    let exports = instance.exports();
    let function = |name: &str| -> Result<Function, PluginError> {
        field(&exports, name)
            .dyn_into::<Function>()
            .map_err(|_| PluginError::invalid(format!("missing export {name}")))
    };
    let init_fn = field(&exports, "_initialize").dyn_into::<Function>().ok();
    let exports = Exports {
        memory: field(&exports, "memory")
            .dyn_into()
            .map_err(|_| PluginError::invalid("missing export memory"))?,
        alloc: function("refmd_alloc")?,
        dealloc: function("refmd_dealloc")?,
        handle: function("refmd_handle")?,
    };
    STATE.with(|state| {
        if let Some(state) = state.borrow_mut().as_mut() {
            state.exports = Some(exports);
            state.logs.begin_request();
        }
    });
    // Call WASI Preview 1 reactor `_initialize()` once if exported.
    if let Some(init) = init_fn {
        init.call0(&JsValue::NULL).map_err(js_error)?;
        flush_logs_to_page();
    }
    Ok(())
}

/// The plugin's functions, taken without holding the state, which the
/// plugin's host calls use while they run.
fn functions() -> Option<(WebAssembly::Memory, Function, Function, Function)> {
    STATE.with(|state| {
        let state = state.borrow();
        let exports = state.as_ref()?.exports.as_ref()?;
        Some((
            exports.memory.clone(),
            exports.alloc.clone(),
            exports.dealloc.clone(),
            exports.handle.clone(),
        ))
    })
}

fn request(data: &JsValue) {
    let id = field(data, "id");
    let request = field(data, "request").as_string().unwrap_or_default();
    let documents: Vec<String> = Array::from(&field(data, "documents"))
        .iter()
        .filter_map(|document| document.as_string())
        .collect();
    let max_response = STATE.with(|state| {
        let mut max_response = crate::dispatch::MAX_VIEW_MESSAGE_BYTES;
        if let Some(state) = state.borrow_mut().as_mut() {
            let request = serde_json::from_str::<Value>(&request).unwrap_or(Value::Null);
            let method = request["method"].as_str().unwrap_or_default();
            max_response = crate::dispatch::max_response_bytes(method);
            state
                .dispatcher
                .begin(method, &request["params"], documents);
            state.services.budget = HostBudget::begin(js_sys::Date::now());
            state.services.exhausted = None;
            state.host_call_bytes = 0;
            state.logs.begin_request();
        }
        max_response
    });
    let outcome = send(request.as_bytes(), max_response);
    flush_logs_to_page();
    match outcome {
        Ok(response) => post(&[
            ("kind", "response".into()),
            ("id", id),
            (
                "response",
                String::from_utf8_lossy(&response).as_ref().into(),
            ),
        ]),
        Err(error) => post(&[
            ("kind", "crashed".into()),
            ("id", id),
            ("message", error.to_string().into()),
        ]),
    }
}

/// Sends an encoded request to the plugin and returns its encoded response.
fn send(request: &[u8], max_response: usize) -> Result<Vec<u8>, PluginError> {
    let (memory, alloc, dealloc, handle) =
        functions().ok_or_else(|| PluginError::failed("the plugin is not running"))?;
    let length = request.len() as u32;
    let pointer = alloc
        .call1(&JsValue::NULL, &JsValue::from(length))
        .map_err(js_error)?
        .as_f64()
        .ok_or_else(|| PluginError::invalid("bad allocation"))? as u32;
    write(&memory, pointer, request)?;
    let packed = handle
        .call2(
            &JsValue::NULL,
            &JsValue::from(pointer),
            &JsValue::from(length),
        )
        .map_err(js_error)?;
    let packed = i64::try_from(BigInt::from(packed))
        .map_err(|_| PluginError::invalid("bad response"))? as u64;
    let (pointer, length) = ((packed >> 32) as u32, packed as u32);
    if (length as usize) > max_response {
        let _ = dealloc.call2(
            &JsValue::NULL,
            &JsValue::from(pointer),
            &JsValue::from(length),
        );
        return Err(PluginError::limit("plugin response exceeds size limit"));
    }
    let response = read(&memory, pointer, length, max_response)?;
    dealloc
        .call2(
            &JsValue::NULL,
            &JsValue::from(pointer),
            &JsValue::from(length),
        )
        .map_err(js_error)?;
    Ok(response)
}

fn bytes(memory: &WebAssembly::Memory) -> Uint8Array {
    Uint8Array::new(&memory.buffer())
}

fn read(
    memory: &WebAssembly::Memory,
    pointer: u32,
    length: u32,
    max_bytes: usize,
) -> Result<Vec<u8>, PluginError> {
    if (length as usize) > max_bytes {
        return Err(PluginError::limit("payload exceeds size limit"));
    }
    let bytes = bytes(memory);
    let end = pointer
        .checked_add(length)
        .filter(|end| *end <= bytes.length())
        .ok_or_else(|| PluginError::invalid("out of bounds"))?;
    Ok(bytes.subarray(pointer, end).to_vec())
}

fn write(memory: &WebAssembly::Memory, pointer: u32, data: &[u8]) -> Result<(), PluginError> {
    let bytes = bytes(memory);
    let end = pointer
        .checked_add(data.len() as u32)
        .filter(|end| *end <= bytes.length())
        .ok_or_else(|| PluginError::invalid("bad allocation"))?;
    bytes.subarray(pointer, end).copy_from(data);
    Ok(())
}

/// The host function: checks and performs a call, then writes its response
/// into memory the plugin allocates.
fn host_call(pointer: i32, length: i32) -> i64 {
    let response = (|| -> Result<(u32, usize), PluginError> {
        let (memory, alloc, _, _) =
            functions().ok_or_else(|| PluginError::failed("the plugin is not running"))?;
        let ptr = pointer as u32;
        let len = length as u32;
        if (len as usize) > crate::dispatch::MAX_BULK_MESSAGE_BYTES {
            return Err(PluginError::limit("host call payload exceeds size limit"));
        }
        STATE.with(|state| -> Result<(), PluginError> {
            let mut state = state.borrow_mut();
            let state = state
                .as_mut()
                .ok_or_else(|| PluginError::failed("the plugin is not running"))?;
            let next_total = state.host_call_bytes.saturating_add(len as usize);
            if next_total > crate::dispatch::MAX_HOST_CALL_BYTES_PER_REQUEST {
                return Err(PluginError::limit(
                    "cumulative host call payload exceeds request limit",
                ));
            }
            state.host_call_bytes = next_total;
            Ok(())
        })?;
        if (len as usize) > crate::dispatch::MAX_VIEW_MESSAGE_BYTES {
            let prefix = read(&memory, ptr, 256, 256)?;
            let suffix = read(&memory, ptr.saturating_add(len - 256), 256, 256)?;
            if !crate::dispatch::host_call_slice_allows_bulk(&prefix)
                && !crate::dispatch::host_call_slice_allows_bulk(&suffix)
            {
                return Err(PluginError::limit("host call payload exceeds size limit"));
            }
        }
        let request = read(&memory, ptr, len, crate::dispatch::MAX_BULK_MESSAGE_BYTES)?;
        let response = STATE.with(|state| {
            let mut state = state.borrow_mut();
            let state = state
                .as_mut()
                .ok_or_else(|| PluginError::failed("the plugin is not running"))?;
            let State {
                dispatcher,
                services,
                ..
            } = state;
            let response = dispatcher.handle(services, &request);
            // A request past its host calls or its deadline ends here.
            if dispatcher.exhausted() {
                return Err(PluginError::limit("too many host calls in one request"));
            }
            match services.exhausted.take() {
                Some(error) => Err(error),
                None => Ok(response),
            }
        })?;
        let pointer = alloc
            .call1(&JsValue::NULL, &JsValue::from(response.len() as u32))
            .map_err(js_error)?
            .as_f64()
            .ok_or_else(|| PluginError::invalid("bad allocation"))? as u32;
        write(&memory, pointer, &response)?;
        Ok((pointer, response.len()))
    })();
    match response {
        Ok((pointer, length)) => ((u64::from(pointer) << 32) | length as u64) as i64,
        // The plugin cannot continue without an answer it could read.
        Err(error) => wasm_bindgen::throw_str(&error.to_string()),
    }
}

fn js_error(error: JsValue) -> PluginError {
    PluginError::failed(describe(&error))
}

fn describe(error: &JsValue) -> String {
    error
        .dyn_ref::<js_sys::Error>()
        .map(|error| String::from(error.message()))
        .or_else(|| error.as_string())
        .unwrap_or_else(|| format!("{error:?}"))
}

/// The shared buffer on which the worker waits for the page's answers.
struct Channel {
    state: Int32Array,
    data: Uint8Array,
}

impl Channel {
    fn new(buffer: &JsValue) -> Result<Self, PluginError> {
        if !buffer.is_instance_of::<js_sys::SharedArrayBuffer>() {
            return Err(PluginError::failed(
                "the page is not isolated, so plugins cannot wait for it",
            ));
        }
        let buffer: &js_sys::SharedArrayBuffer = buffer.unchecked_ref();
        Ok(Self {
            state: Int32Array::new_with_byte_offset_and_length(buffer, 0, 3),
            data: Uint8Array::new_with_byte_offset_and_length(
                buffer,
                CHANNEL_HEADER as u32,
                CHANNEL_DATA as u32,
            ),
        })
    }

    /// Sends a host call to the page and waits for its encoded response.
    fn ask(&self, call: &Value) -> Result<Vec<u8>, PluginError> {
        js_sys::Atomics::store(&self.state, 0, 0).map_err(js_error)?;
        post(&[("kind", "host".into()), ("call", call.to_string().into())]);
        let mut response = Vec::new();
        loop {
            while js_sys::Atomics::load(&self.state, 0).map_err(js_error)? == 0 {
                js_sys::Atomics::wait(&self.state, 0, 0).map_err(js_error)?;
            }
            let total = js_sys::Atomics::load(&self.state, 1).map_err(js_error)? as usize;
            let part = js_sys::Atomics::load(&self.state, 2).map_err(js_error)? as usize;
            response.extend(
                self.data
                    .subarray(0, part.min(CHANNEL_DATA) as u32)
                    .to_vec(),
            );
            if response.len() >= total || part == 0 {
                return Ok(response);
            }
            js_sys::Atomics::store(&self.state, 0, 0).map_err(js_error)?;
            post(&[("kind", "more".into())]);
        }
    }
}

/// What the worker does for a plugin after its grants are checked.
struct WorkerServices {
    channel: Channel,
    /// The client's own origin, which plugins never reach: its requests
    /// would carry the user's cookies.
    origin: String,
    /// What the current request has used of the calls that pause its CPU
    /// time limit, and why it was stopped, if it was.
    budget: HostBudget,
    exhausted: Option<PluginError>,
}

impl WorkerServices {
    /// Runs a host call whose time does not count against the CPU time
    /// limit, within the request's budget of such calls.
    fn paused<T>(
        &mut self,
        call: impl FnOnce(&mut Self) -> Result<T, PluginError>,
    ) -> Result<T, PluginError> {
        if let Err(error) = self.budget.admit(js_sys::Date::now()) {
            self.exhausted = Some(error.clone());
            return Err(error);
        }
        post(&[("kind", "paused".into())]);
        let result = call(self);
        post(&[("kind", "resumed".into())]);
        result
    }

    /// Asks the page to perform a host call.
    fn page(&mut self, method: &str, params: Value) -> Result<Value, PluginError> {
        let call = json!({ "method": method, "params": params });
        let response = self.paused(|services| services.channel.ask(&call))?;
        let response: Value = serde_json::from_slice(&response)
            .map_err(|error| PluginError::failed(error.to_string()))?;
        if let Some(result) = response.get("result") {
            return Ok(result.clone());
        }
        let code = match response["error"]["code"].as_str() {
            Some("denied") => "denied",
            Some("invalid") => "invalid",
            Some("not_found") => "not_found",
            Some("limit") => "limit",
            Some("unavailable") => "unavailable",
            Some("untrusted_host_key") => "untrusted_host_key",
            Some("host_key_mismatch") => "host_key_mismatch",
            Some("auth_failed") => "auth_failed",
            _ => "failed",
        };
        Err(PluginError::new(
            code,
            response["error"]["message"].as_str().unwrap_or_default(),
        ))
    }
}

impl Services for WorkerServices {
    fn engine(&mut self, method: &str, params: &Value) -> Result<Value, PluginError> {
        self.page(method, params.clone())
    }

    /// The page performs the interface's host functions; `reads` goes with
    /// the call, as the page does not see the plugin's grants.
    fn client(&mut self, method: &str, params: &Value, reads: bool) -> Result<Value, PluginError> {
        self.page(method, json!({ "params": params, "reads": reads }))
    }

    fn notify(&mut self, _plugin: &str, message: &Value) -> Result<Value, PluginError> {
        self.page("notify", message.clone())
    }

    fn time_now(&mut self) -> Result<Value, PluginError> {
        Ok(Value::from(js_sys::Date::now() as u64))
    }

    fn time_offset(&mut self) -> Result<Value, PluginError> {
        // The browser gives minutes west of UTC.
        let west = js_sys::Date::new_0().get_timezone_offset();
        Ok(Value::from(-(west as i64)))
    }

    /// One HTTPS request by section 2.5. When the optional RefMD Companion
    /// browser extension is active on the page, routes the validated request
    /// through the main thread to the extension (avoiding CORS limits directly
    /// from the user's browser, with cookies omitted). Otherwise falls back to
    /// synchronous browser-direct CORS `XmlHttpRequest`. RefMD's Git relay is
    /// never exposed to third-party plugins.
    fn fetch(&mut self, request: &Value) -> Result<Value, PluginError> {
        let origin = self.origin.clone();
        let validated = validate_fetch(request, &origin)?;
        // Enforce active-workspace `Permission::PersonalPlugins` policy on the
        // main thread before issuing any outbound request, and detect whether
        // the RefMD Companion extension is active on the page.
        let check = self.page("network.check", json!({}))?;
        let remaining_ms = match self.budget.remaining_ms(js_sys::Date::now()) {
            Ok(ms) => ms,
            Err(error) => {
                self.exhausted = Some(error.clone());
                return Err(error);
            }
        };
        let clamped_wall = remaining_ms < FETCH_TIMEOUT;
        let timeout_ms = remaining_ms.min(FETCH_TIMEOUT);
        if check.get("extension").and_then(Value::as_bool) == Some(true) {
            let mut ext_payload = validated.to_extension_json();
            if let Some(obj) = ext_payload.as_object_mut() {
                obj.insert("timeout_ms".into(), Value::from(timeout_ms));
                obj.insert("clamped_wall".into(), Value::from(clamped_wall));
            }
            match self.page("network.fetch", ext_payload) {
                Ok(response) => return validate_extension_response(response),
                Err(error) if error.code == "unavailable" => {
                    // Extension became unavailable mid-session; fall back to
                    // browser-direct CORS XHR.
                }
                Err(error) => {
                    if error.code == "limit" && clamped_wall {
                        self.exhausted = Some(error.clone());
                    }
                    return Err(error);
                }
            }
        }
        let next_remaining = match self.budget.remaining_ms(js_sys::Date::now()) {
            Ok(ms) => ms,
            Err(error) => {
                self.exhausted = Some(error.clone());
                return Err(error);
            }
        };
        let xhr_clamped = next_remaining < FETCH_TIMEOUT;
        let xhr_timeout = next_remaining.min(FETCH_TIMEOUT);
        let outcome = self.paused(|_| fetch_xhr(&validated, xhr_timeout, xhr_clamped));
        if let Err(ref error) = outcome
            && error.code == "limit"
            && xhr_clamped
        {
            self.exhausted = Some(error.clone());
        }
        outcome
    }

    fn stream_start(&mut self, request: &Value) -> Result<Value, PluginError> {
        let origin = self.origin.clone();
        let validated = validate_fetch(request, &origin)?;
        let mut payload = validated.to_extension_json();
        if let Some(obj) = payload.as_object_mut() {
            if let Some(fmt) = request.get("format").filter(|v| !v.is_null()) {
                obj.insert("format".into(), fmt.clone());
            }
            if let Some(inst) = request.get("instance").filter(|v| !v.is_null()) {
                obj.insert("instance".into(), inst.clone());
            }
        }
        self.page("network.stream", payload)
    }

    fn stream_cancel(&mut self, stream: &str) -> Result<Value, PluginError> {
        self.page("network.cancel", json!({ "stream": stream }))
    }
}

const MAX_BODY: usize = 64 << 20;
const FETCH_TIMEOUT: u32 = 30_000;

struct ValidatedFetch {
    url: String,
    method: String,
    headers: serde_json::Map<String, Value>,
    body: Option<Vec<u8>>,
    body_b64: Option<String>,
}

impl ValidatedFetch {
    fn to_extension_json(&self) -> Value {
        let mut obj = serde_json::Map::new();
        obj.insert("url".into(), Value::String(self.url.clone()));
        obj.insert("method".into(), Value::String(self.method.clone()));
        if !self.headers.is_empty() {
            obj.insert("headers".into(), Value::Object(self.headers.clone()));
        }
        if let Some(body) = &self.body_b64 {
            obj.insert("body".into(), Value::String(body.clone()));
        }
        Value::Object(obj)
    }
}

fn validate_fetch(request: &Value, own_origin: &str) -> Result<ValidatedFetch, PluginError> {
    use base64ct::{Base64, Encoding as _};
    let url = request["url"]
        .as_str()
        .ok_or_else(|| PluginError::invalid("no url"))?;
    let _capability = Capability::network_for(url).ok_or_else(|| {
        PluginError::invalid(
            "not an HTTPS or explicit-port loopback HTTP URL without user information",
        )
    })?;
    if crate::capability::is_forbidden_target_origin(url, own_origin) {
        return Err(PluginError::denied(
            "plugins cannot reach the client's server",
        ));
    }
    let method = request["method"].as_str().unwrap_or("GET");
    if !["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE"].contains(&method) {
        return Err(PluginError::invalid("unsupported method"));
    }
    let (body, body_b64) = match request["body"].as_str() {
        Some(raw) => {
            let decoded =
                Base64::decode_vec(raw).map_err(|_| PluginError::invalid("body is not base64"))?;
            if decoded.len() > MAX_BODY {
                return Err(PluginError::limit("request body larger than 64 MiB"));
            }
            (Some(decoded), Some(raw.to_owned()))
        }
        None => (None, None),
    };
    let mut headers = serde_json::Map::new();
    if let Some(raw_headers) = request["headers"].as_object() {
        for (name, value) in raw_headers {
            let lower = name.to_ascii_lowercase();
            if ["host", "content-length", "connection", "cookie"].contains(&lower.as_str()) {
                continue;
            }
            if let Some(value) = value.as_str() {
                headers.insert(name.clone(), Value::String(value.to_owned()));
            }
        }
    }
    Ok(ValidatedFetch {
        url: url.to_owned(),
        method: method.to_owned(),
        headers,
        body,
        body_b64,
    })
}

fn validate_extension_response(response: Value) -> Result<Value, PluginError> {
    use base64ct::{Base64, Encoding as _};
    let status = response["status"]
        .as_u64()
        .and_then(|n| u16::try_from(n).ok())
        .filter(|&n| (100..=599).contains(&n))
        .ok_or_else(|| PluginError::failed("RefMD Companion returned an invalid status"))?;
    let headers = response["headers"].as_object().cloned().unwrap_or_default();
    let body_b64 = response["body"].as_str().unwrap_or("");
    if !body_b64.is_empty() {
        let decoded = Base64::decode_vec(body_b64)
            .map_err(|_| PluginError::failed("RefMD Companion returned invalid base64 body"))?;
        if decoded.len() > MAX_BODY {
            return Err(PluginError::limit("response body larger than 64 MiB"));
        }
    }
    Ok(json!({
        "status": status,
        "headers": headers,
        "body": body_b64,
    }))
}

fn fetch_xhr(
    validated: &ValidatedFetch,
    timeout_ms: u32,
    clamped_wall: bool,
) -> Result<Value, PluginError> {
    use base64ct::{Base64, Encoding as _};
    let xhr = XmlHttpRequest::new().map_err(js_error)?;
    xhr.open_with_async(&validated.method, &validated.url, false)
        .map_err(js_error)?;
    xhr.set_response_type(XmlHttpRequestResponseType::Arraybuffer);
    // A worker's synchronous request may have a timeout, unlike a page's.
    xhr.set_timeout(timeout_ms);
    for (name, value) in &validated.headers {
        if let Some(value) = value.as_str() {
            // Headers the browser forbids are refused by it; the
            // request goes on without them.
            let _ = xhr.set_request_header(name, value);
        }
    }
    let sent = match &validated.body {
        Some(body) => xhr.send_with_opt_u8_array(Some(body)),
        None => xhr.send(),
    };
    sent.map_err(|error| {
        if describe(&error).to_ascii_lowercase().contains("timeout") {
            if clamped_wall {
                PluginError::limit("request wall-clock deadline exceeded")
            } else {
                PluginError::failed("the server did not answer within 30 seconds")
            }
        } else {
            PluginError::failed(describe(&error))
        }
    })?;
    let status = xhr.status().map_err(js_error)?;
    if status == 0 {
        return Err(PluginError::failed(
            "the request failed, or the server does not allow it from a browser (install the RefMD Companion extension or use the desktop app for non-CORS APIs)",
        ));
    }
    // The browser follows redirects itself. One to another origin was made,
    // but its answer is withheld: the plugin gets a redirect to it, as on
    // the desktop, and needs a grant for that origin to follow it.
    let final_url = xhr.response_url();
    if crate::browser::redirected_away(&validated.url, &final_url) {
        return Ok(json!({
            "status": 302,
            "headers": { "location": final_url },
            "body": "",
        }));
    }
    let mut headers = serde_json::Map::new();
    for line in xhr
        .get_all_response_headers()
        .map_err(js_error)?
        .split("\r\n")
    {
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim().to_ascii_lowercase();
            let value = value.trim();
            match headers.get_mut(&name) {
                Some(Value::String(existing)) => {
                    existing.push_str(", ");
                    existing.push_str(value);
                }
                _ => {
                    headers.insert(name, value.into());
                }
            }
        }
    }
    let response = xhr.response().map_err(js_error)?;
    let body = if response.is_null() || response.is_undefined() {
        Vec::new()
    } else {
        Uint8Array::new(&response).to_vec()
    };
    if body.len() > MAX_BODY {
        return Err(PluginError::limit("response body larger than 64 MiB"));
    }
    Ok(json!({
        "status": status,
        "headers": headers,
        "body": Base64::encode_string(&body),
    }))
}

fn flush_logs_to_page() {
    let entries = STATE.with(|state| {
        state
            .borrow_mut()
            .as_mut()
            .map(|s| s.logs.drain())
            .unwrap_or_default()
    });
    if entries.is_empty() {
        return;
    }
    let payload: Vec<Value> = entries
        .into_iter()
        .map(|entry| {
            json!({
                "stream": entry.stream.as_str(),
                "message": entry.message,
            })
        })
        .collect();
    if let Ok(encoded) = serde_json::to_string(&payload) {
        post(&[("kind", "logs".into()), ("entries", encoded.into())]);
    }
}

fn worker_memory() -> Option<WebAssembly::Memory> {
    STATE.with(|state| Some(state.borrow().as_ref()?.exports.as_ref()?.memory.clone()))
}

fn wasi_write_u32(ptr: i32, value: u32) -> i32 {
    let Some(memory) = worker_memory() else {
        return errno::FAULT;
    };
    if write(&memory, ptr as u32, &value.to_le_bytes()).is_err() {
        return errno::FAULT;
    }
    errno::SUCCESS
}

fn wasi_write_u64(ptr: i32, value: u64) -> i32 {
    let Some(memory) = worker_memory() else {
        return errno::FAULT;
    };
    if write(&memory, ptr as u32, &value.to_le_bytes()).is_err() {
        return errno::FAULT;
    }
    errno::SUCCESS
}

/// Builds the browser-side `wasi_snapshot_preview1` import object mirroring
/// `native::wasi` (CSPRNG, 1 ms quantized clocks, stdout/stderr log capture,
/// empty argv/env, and explicit denial of host filesystem & sockets).
fn build_wasi_imports() -> Result<Object, PluginError> {
    let wasi = Object::new();

    macro_rules! bind {
        ($name:expr, $closure:expr) => {{
            let c = $closure;
            Reflect::set(&wasi, &JsValue::from_str($name), c.as_ref()).map_err(js_error)?;
            c.forget();
        }};
    }

    // 1. Web Crypto CSPRNG (`random_get`), chunked to 65536 bytes per spec.
    bind!(
        "random_get",
        Closure::<dyn FnMut(i32, i32) -> i32>::new(|buf_ptr: i32, buf_len: i32| {
            let len = buf_len as u32 as usize;
            if len > MAX_RANDOM_BYTES {
                return errno::INVAL;
            }
            let Some(memory) = worker_memory() else {
                return errno::FAULT;
            };
            let Ok(crypto) = scope().crypto() else {
                return errno::NOSYS;
            };
            let mut buf = vec![0u8; len];
            for chunk in buf.chunks_mut(65_536) {
                if crypto.get_random_values_with_u8_array(chunk).is_err() {
                    return errno::NOSYS;
                }
            }
            if write(&memory, buf_ptr as u32, &buf).is_err() {
                return errno::FAULT;
            }
            errno::SUCCESS
        })
    );

    // 2. Quantized clocks (`clock_time_get`, `clock_res_get`).
    bind!(
        "clock_time_get",
        Closure::<dyn FnMut(i32, i64, i32) -> i32>::new(
            |clock_id: i32, _precision: i64, time_out: i32| {
                let ns = match clock_id {
                    clock::REALTIME => (js_sys::Date::now().max(0.0) * 1_000_000.0) as u64,
                    clock::MONOTONIC => {
                        let started = STATE.with(|s| {
                            s.borrow()
                                .as_ref()
                                .map(|st| st.started_ms)
                                .unwrap_or_else(js_sys::Date::now)
                        });
                        ((js_sys::Date::now() - started).max(0.0) * 1_000_000.0) as u64
                    }
                    _ => return errno::INVAL,
                };
                wasi_write_u64(time_out, quantize_ns(ns))
            }
        )
    );
    bind!(
        "clock_res_get",
        Closure::<dyn FnMut(i32, i32) -> i32>::new(|clock_id: i32, res_out: i32| {
            if !matches!(clock_id, clock::REALTIME | clock::MONOTONIC) {
                return errno::INVAL;
            }
            wasi_write_u64(res_out, CLOCK_QUANTUM_NS)
        })
    );

    // 3. Stdout/stderr diagnostic logging (`fd_write`, `fd_fdstat_get`).
    bind!(
        "fd_write",
        Closure::<dyn FnMut(i32, i32, i32, i32) -> i32>::new(
            |fd: i32, iovs_ptr: i32, iovs_len: i32, nwritten_out: i32| {
                let Some(stream) = crate::wasi::stdio_stream(fd) else {
                    return errno::BADF;
                };
                let count = (iovs_len as u32 as usize).min(MAX_IOVS);
                let Some(memory) = worker_memory() else {
                    return errno::FAULT;
                };
                let Ok(iov_bytes) =
                    read(&memory, iovs_ptr as u32, (count * 8) as u32, MAX_IOVS * 8)
                else {
                    return errno::FAULT;
                };
                let mut total_written: u32 = 0;
                let mut collected = Vec::new();
                for (ptr, len) in crate::wasi::parse_iovecs(&iov_bytes) {
                    if len == 0 {
                        continue;
                    }
                    let safe_len = len.min(crate::wasi::MAX_IOV_SLICE_BYTES as u32);
                    let Ok(slice) = read(&memory, ptr, safe_len, crate::wasi::MAX_IOV_SLICE_BYTES)
                    else {
                        return errno::FAULT;
                    };
                    collected.extend_from_slice(&slice);
                    total_written = total_written.saturating_add(len);
                }
                STATE.with(|state| {
                    if let Some(st) = state.borrow_mut().as_mut() {
                        st.logs.push_bytes(stream, &collected);
                    }
                });
                wasi_write_u32(nwritten_out, total_written)
            }
        )
    );
    bind!(
        "fd_fdstat_get",
        Closure::<dyn FnMut(i32, i32) -> i32>::new(|fd: i32, stat_out: i32| {
            if !matches!(fd, 1 | 2) {
                return errno::BADF;
            }
            let Some(memory) = worker_memory() else {
                return errno::FAULT;
            };
            if write(&memory, stat_out as u32, &stdio_fdstat_bytes()).is_err() {
                return errno::FAULT;
            }
            errno::SUCCESS
        })
    );

    // 4. Empty argv & env (zero host leakage).
    bind!(
        "args_sizes_get",
        Closure::<dyn FnMut(i32, i32) -> i32>::new(|argc_out: i32, buf_size_out: i32| {
            let rc = wasi_write_u32(argc_out, 0);
            if rc != errno::SUCCESS {
                return rc;
            }
            wasi_write_u32(buf_size_out, 0)
        })
    );
    bind!(
        "args_get",
        Closure::<dyn FnMut(i32, i32) -> i32>::new(|_: i32, _: i32| errno::SUCCESS)
    );
    bind!(
        "environ_sizes_get",
        Closure::<dyn FnMut(i32, i32) -> i32>::new(|count_out: i32, buf_size_out: i32| {
            let rc = wasi_write_u32(count_out, 0);
            if rc != errno::SUCCESS {
                return rc;
            }
            wasi_write_u32(buf_size_out, 0)
        })
    );
    bind!(
        "environ_get",
        Closure::<dyn FnMut(i32, i32) -> i32>::new(|_: i32, _: i32| errno::SUCCESS)
    );

    // 5. Process exit -> JS throw (caught as clean plugin error).
    bind!(
        "proc_exit",
        Closure::<dyn FnMut(i32) -> Result<(), JsValue>>::new(|code: i32| {
            Err(JsValue::from_str(&format!(
                "plugin exited with status {code}"
            )))
        })
    );

    // 6. Scheduler helpers (`sched_yield`, clock-only `poll_oneoff`).
    bind!(
        "sched_yield",
        Closure::<dyn FnMut() -> i32>::new(|| errno::SUCCESS)
    );
    bind!(
        "poll_oneoff",
        Closure::<dyn FnMut(i32, i32, i32, i32) -> i32>::new(
            |in_ptr: i32, out_ptr: i32, nsubscriptions: i32, nevents_out: i32| {
                let count = nsubscriptions as u32 as usize;
                if count == 0 || count > crate::wasi::MAX_POLL_SUBSCRIPTIONS {
                    return errno::INVAL;
                }
                let Some(memory) = worker_memory() else {
                    return errno::FAULT;
                };
                let Ok(subs) = read(
                    &memory,
                    in_ptr as u32,
                    (count * 48) as u32,
                    crate::wasi::MAX_POLL_SUBSCRIPTIONS * 48,
                ) else {
                    return errno::FAULT;
                };
                let now_real = (js_sys::Date::now().max(0.0) * 1_000_000.0) as u64;
                let started = STATE.with(|s| {
                    s.borrow()
                        .as_ref()
                        .map(|st| st.started_ms)
                        .unwrap_or_else(js_sys::Date::now)
                });
                let now_mono = ((js_sys::Date::now() - started).max(0.0) * 1_000_000.0) as u64;
                let (events, _) =
                    match crate::wasi::parse_poll_subscriptions(&subs, now_mono, now_real) {
                        Ok(parsed) => parsed,
                        Err(code) => return code,
                    };
                if write(&memory, out_ptr as u32, &events).is_err() {
                    return errno::FAULT;
                }
                wasi_write_u32(nevents_out, count as u32)
            }
        )
    );

    // 7. Explicit deny stubs for filesystem & sockets. In JavaScript, a 0-arg
    // function ignores extra arguments passed by WebAssembly, keeping arity-9
    // imports like `path_open` clean within wasm-bindgen's closure trait bounds.
    let bind_const = |name: &str, code: i32| -> Result<(), PluginError> {
        let c = Closure::<dyn FnMut() -> i32>::new(move || code);
        Reflect::set(&wasi, &JsValue::from_str(name), c.as_ref()).map_err(js_error)?;
        c.forget();
        Ok(())
    };
    for &(name, code) in crate::wasi::DENY_STUBS {
        bind_const(name, code)?;
    }

    Ok(wasi)
}
