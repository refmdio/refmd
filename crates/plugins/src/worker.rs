//! The web client's plugin worker (docs/plugins.md, sections 2 and 6): one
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

pub use crate::browser::{CHANNEL_DATA, CHANNEL_HEADER};
use crate::browser::{FETCH_TIMEOUT, HostBudget};
/// Request and response bodies of network requests (section 2.5).
const MAX_BODY: usize = 64 << 20;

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
    let channel = Channel::new(&field(data, "channel"))?;
    let origin = scope().location().origin();
    STATE.with(|state| {
        *state.borrow_mut() = Some(State {
            dispatcher: Dispatcher::new(plugin, grants),
            services: WorkerServices {
                channel,
                origin,
                budget: HostBudget::default(),
                exhausted: None,
            },
            exports: None,
        });
    });

    let call = Closure::<dyn FnMut(i32, i32) -> i64>::new(host_call);
    let host = Object::new();
    Reflect::set(&host, &"call".into(), call.as_ref()).map_err(js_error)?;
    let imports = Object::new();
    Reflect::set(&imports, &"refmd".into(), &host).map_err(js_error)?;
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
        }
    });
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
    STATE.with(|state| {
        if let Some(state) = state.borrow_mut().as_mut() {
            let method = serde_json::from_str::<Value>(&request)
                .ok()
                .and_then(|request| request["method"].as_str().map(str::to_owned))
                .unwrap_or_default();
            state.dispatcher.begin(&method, documents);
            state.services.budget = HostBudget::begin(js_sys::Date::now());
            state.services.exhausted = None;
        }
    });
    match send(request.as_bytes()) {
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
fn send(request: &[u8]) -> Result<Vec<u8>, PluginError> {
    let (memory, alloc, dealloc, handle) =
        functions().ok_or_else(|| PluginError::failed("the plugin is not running"))?;
    let length = request.len() as u32;
    let pointer = alloc
        .call1(&JsValue::NULL, &JsValue::from(length))
        .map_err(trap)?
        .as_f64()
        .ok_or_else(|| PluginError::invalid("bad allocation"))? as u32;
    write(&memory, pointer, request)?;
    let packed = handle
        .call2(
            &JsValue::NULL,
            &JsValue::from(pointer),
            &JsValue::from(length),
        )
        .map_err(trap)?;
    let packed = i64::try_from(BigInt::from(packed))
        .map_err(|_| PluginError::invalid("bad response"))? as u64;
    let (pointer, length) = ((packed >> 32) as u32, packed as u32);
    let response = read(&memory, pointer, length)?;
    dealloc
        .call2(
            &JsValue::NULL,
            &JsValue::from(pointer),
            &JsValue::from(length),
        )
        .map_err(trap)?;
    Ok(response)
}

fn bytes(memory: &WebAssembly::Memory) -> Uint8Array {
    Uint8Array::new(&memory.buffer())
}

fn read(memory: &WebAssembly::Memory, pointer: u32, length: u32) -> Result<Vec<u8>, PluginError> {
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
        let request = read(&memory, pointer as u32, length as u32)?;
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
            .map_err(trap)?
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

fn trap(error: JsValue) -> PluginError {
    PluginError::failed(describe(&error))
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
            _ => "failed",
        };
        Err(PluginError::new(
            code,
            response["error"]["message"].as_str().unwrap_or_default(),
        ))
    }
}

impl Services for WorkerServices {
    fn documents_list(&mut self, workspace: Option<&str>) -> Result<Value, PluginError> {
        self.page("documents.list", json!({ "workspace": workspace }))
    }

    fn folders_list(&mut self, workspace: Option<&str>) -> Result<Value, PluginError> {
        self.page("folders.list", json!({ "workspace": workspace }))
    }

    fn document_get(&mut self, document: &str) -> Result<Value, PluginError> {
        self.page("document.get", json!({ "document": document }))
    }

    fn document_create(&mut self, request: &Value) -> Result<Value, PluginError> {
        self.page("document.create", request.clone())
    }

    fn folder_create(&mut self, request: &Value) -> Result<Value, PluginError> {
        self.page("folder.create", request.clone())
    }

    fn document_edit(&mut self, document: &str, edit: &Value) -> Result<Value, PluginError> {
        let mut params = edit.clone();
        params["document"] = document.into();
        self.page("document.edit", params)
    }

    fn data_get(&mut self, _plugin: &str, place: &Value) -> Result<Value, PluginError> {
        self.page("data.get", json!({ "place": place }))
    }

    fn data_set(
        &mut self,
        _plugin: &str,
        place: &Value,
        value: &Value,
    ) -> Result<Value, PluginError> {
        self.page("data.set", json!({ "place": place, "value": value }))
    }

    fn credential_get(&mut self, _plugin: &str, name: &str) -> Result<Value, PluginError> {
        self.page("credentials.get", json!({ "name": name }))
    }

    fn credential_set(
        &mut self,
        _plugin: &str,
        name: &str,
        value: Option<&str>,
    ) -> Result<Value, PluginError> {
        self.page("credentials.set", json!({ "name": name, "value": value }))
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

    fn documents_list_own(&mut self, request: &Value) -> Result<Value, PluginError> {
        self.page("documents.list_own", request.clone())
    }

    fn document_create_own(&mut self, request: &Value) -> Result<Value, PluginError> {
        self.page("document.create_own", request.clone())
    }

    fn workspace_open(&mut self, request: &Value) -> Result<Value, PluginError> {
        self.page("workspace.open", request.clone())
    }

    fn document_edit_own(&mut self, document: &str, edit: &Value) -> Result<Value, PluginError> {
        let mut params = edit.clone();
        params["document"] = document.into();
        self.page("document.edit_own", params)
    }

    /// One HTTPS request by section 2.5, made synchronously, which a worker
    /// may do. The browser sends no cookies to other origins, and only
    /// reaches servers that allow it by CORS.
    fn fetch(&mut self, request: &Value) -> Result<Value, PluginError> {
        let origin = self.origin.clone();
        self.paused(|_| fetch(request, &origin))
    }
}

fn fetch(request: &Value, own_origin: &str) -> Result<Value, PluginError> {
    use base64ct::{Base64, Encoding};
    let url = request["url"]
        .as_str()
        .ok_or_else(|| PluginError::invalid("no url"))?;
    let capability = Capability::network_for(url)
        .ok_or_else(|| PluginError::invalid("not an HTTPS URL without user information"))?;
    if String::from(capability).strip_prefix("network:") == Some(own_origin) {
        return Err(PluginError::denied(
            "plugins cannot reach the client's server",
        ));
    }
    let method = request["method"].as_str().unwrap_or("GET");
    if !["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE"].contains(&method) {
        return Err(PluginError::invalid("unsupported method"));
    }
    let body = match request["body"].as_str() {
        Some(body) => {
            Some(Base64::decode_vec(body).map_err(|_| PluginError::invalid("body is not base64"))?)
        }
        None => None,
    };
    if body.as_ref().is_some_and(|body| body.len() > MAX_BODY) {
        return Err(PluginError::limit("request body larger than 64 MiB"));
    }
    let xhr = XmlHttpRequest::new().map_err(js_error)?;
    xhr.open_with_async(method, url, false).map_err(js_error)?;
    xhr.set_response_type(XmlHttpRequestResponseType::Arraybuffer);
    // A worker's synchronous request may have a timeout, unlike a page's.
    xhr.set_timeout(FETCH_TIMEOUT);
    if let Some(headers) = request["headers"].as_object() {
        for (name, value) in headers {
            let lower = name.to_ascii_lowercase();
            if ["host", "content-length", "connection", "cookie"].contains(&lower.as_str()) {
                continue;
            }
            if let Some(value) = value.as_str() {
                // Headers the browser forbids are refused by it; the
                // request goes on without them.
                let _ = xhr.set_request_header(name, value);
            }
        }
    }
    let sent = match &body {
        Some(body) => xhr.send_with_opt_u8_array(Some(body)),
        None => xhr.send(),
    };
    sent.map_err(|error| {
        if describe(&error).to_ascii_lowercase().contains("timeout") {
            PluginError::failed("the server did not answer within 30 seconds")
        } else {
            PluginError::failed(describe(&error))
        }
    })?;
    let status = xhr.status().map_err(js_error)?;
    if status == 0 {
        return Err(PluginError::failed(
            "the request failed, or the server does not allow it from a browser",
        ));
    }
    // The browser follows redirects itself. One to another origin was made,
    // but its answer is withheld: the plugin gets a redirect to it, as on
    // the desktop, and needs a grant for that origin to follow it.
    let final_url = xhr.response_url();
    if crate::browser::redirected_away(url, &final_url) {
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
