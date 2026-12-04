//! Writes RefMD plugins in Rust (`docs/plugins.md`).
//!
//! A plugin implements [`Plugin`] and registers it with [`plugin!`], which
//! exports the memory interface of section 2. The manifest is attached with
//! [`manifest!`]. Host functions are called through [`call`].
//!
//! The interface uses raw memory addresses, which are what WebAssembly
//! exports exchange. The functions that dereference them are `unsafe` and are
//! only called by the host through the exports.

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

/// A failure returned to the client or received from it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    /// `denied`, `invalid`, `not_found`, `limit`, or `failed`.
    pub code: String,
    pub message: String,
}

impl Error {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new("invalid", message)
    }

    pub fn failed(message: impl Into<String>) -> Self {
        Self::new("failed", message)
    }
}

/// A plugin: handles the requests the client sends.
pub trait Plugin: Default {
    /// Handles one request. `method` is, for example, `render` or
    /// `command.run`.
    fn handle(&mut self, method: &str, params: Value) -> Result<Value, Error>;
}

/// Handles an encoded request with `plugin` and returns the encoded response.
pub fn dispatch(plugin: &mut impl Plugin, request: &[u8]) -> Vec<u8> {
    let response = match serde_json::from_slice::<Value>(request) {
        Ok(request) => {
            let method = request
                .get("method")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let params = request.get("params").cloned().unwrap_or(Value::Null);
            match plugin.handle(&method, params) {
                Ok(result) => json!({ "result": result }),
                Err(error) => json!({ "error": { "code": error.code, "message": error.message } }),
            }
        }
        Err(error) => json!({ "error": { "code": "invalid", "message": error.to_string() } }),
    };
    serde_json::to_vec(&response).expect("JSON")
}

/// Deserializes request parameters.
pub fn params<T: DeserializeOwned>(params: Value) -> Result<T, Error> {
    serde_json::from_value(params).map_err(|error| Error::invalid(error.to_string()))
}

#[cfg(target_arch = "wasm32")]
#[allow(unsafe_code)]
#[link(wasm_import_module = "refmd")]
unsafe extern "C" {
    #[link_name = "call"]
    fn host_call(pointer: *const u8, length: usize) -> u64;
}

/// Calls a host function, such as `document.get` or `data.set`.
pub fn call<P: Serialize, R: DeserializeOwned>(method: &str, params: &P) -> Result<R, Error> {
    let request = serde_json::to_vec(&json!({ "method": method, "params": params })).expect("JSON");
    let response = host(&request);
    let response: Value =
        serde_json::from_slice(&response).map_err(|error| Error::failed(error.to_string()))?;
    if let Some(result) = response.get("result") {
        return serde_json::from_value(result.clone())
            .map_err(|error| Error::failed(error.to_string()));
    }
    let error = response.get("error").cloned().unwrap_or(Value::Null);
    Err(Error::new(
        error
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("failed"),
        error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    ))
}

#[cfg(target_arch = "wasm32")]
fn host(request: &[u8]) -> Vec<u8> {
    // SAFETY: the host reads `request` and writes the response into memory it
    // allocates with `refmd_alloc`, whose ownership passes to this function.
    #[allow(unsafe_code)]
    unsafe {
        let packed = host_call(request.as_ptr(), request.len());
        let (pointer, length) = (
            (packed >> 32) as usize as *mut u8,
            (packed & 0xffff_ffff) as usize,
        );
        Vec::from_raw_parts(pointer, length, length)
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn host(_request: &[u8]) -> Vec<u8> {
    br#"{"error":{"code":"failed","message":"no host outside WebAssembly"}}"#.to_vec()
}

/// Registers a plugin type and exports the interface of `docs/plugins.md`,
/// section 2.1.
#[macro_export]
macro_rules! plugin {
    ($plugin:ty) => {
        #[allow(unsafe_code)]
        mod __refmd_plugin_exports {
            use std::cell::RefCell;

            thread_local! {
                static PLUGIN: RefCell<$plugin> = RefCell::new(<$plugin as Default>::default());
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn refmd_alloc(size: usize) -> *mut u8 {
                let mut buffer = Vec::<u8>::with_capacity(size);
                let pointer = buffer.as_mut_ptr();
                std::mem::forget(buffer);
                pointer
            }

            /// # Safety
            ///
            /// `pointer` and `size` describe a buffer from `refmd_alloc`.
            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn refmd_dealloc(pointer: *mut u8, size: usize) {
                // SAFETY: the buffer was allocated by `refmd_alloc` with this
                // capacity.
                drop(unsafe { Vec::from_raw_parts(pointer, 0, size) });
            }

            /// # Safety
            ///
            /// `pointer` and `length` describe a request the host wrote into a
            /// buffer from `refmd_alloc`.
            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn refmd_handle(pointer: *mut u8, length: usize) -> u64 {
                // SAFETY: the host wrote `length` bytes into this buffer, which
                // it allocated with `refmd_alloc(length)` and passes to us.
                let request = unsafe { Vec::from_raw_parts(pointer, length, length) };
                let mut response =
                    PLUGIN.with(|plugin| $crate::dispatch(&mut *plugin.borrow_mut(), &request));
                response.shrink_to_fit();
                let (pointer, length) = (response.as_mut_ptr(), response.len());
                std::mem::forget(response);
                ((pointer as usize as u64) << 32) | length as u64
            }
        }
    };
}

/// Attaches the manifest, a UTF-8 JSON string literal, to the module.
#[macro_export]
macro_rules! manifest {
    ($json:literal) => {
        const __REFMD_PLUGIN_MANIFEST_TEXT: &str = $json;

        #[unsafe(link_section = "refmd-plugin")]
        #[used]
        static __REFMD_PLUGIN_MANIFEST: [u8; __REFMD_PLUGIN_MANIFEST_TEXT.len()] = {
            let bytes = __REFMD_PLUGIN_MANIFEST_TEXT.as_bytes();
            let mut out = [0u8; __REFMD_PLUGIN_MANIFEST_TEXT.len()];
            let mut index = 0;
            while index < bytes.len() {
                out[index] = bytes[index];
                index += 1;
            }
            out
        };
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Echo {
        calls: u32,
    }

    impl Plugin for Echo {
        fn handle(&mut self, method: &str, params: Value) -> Result<Value, Error> {
            self.calls += 1;
            match method {
                "echo" => Ok(json!({ "params": params, "calls": self.calls })),
                _ => Err(Error::new("not_found", method)),
            }
        }
    }

    #[test]
    fn requests_are_dispatched_to_the_plugin() {
        let mut plugin = Echo::default();
        let response = dispatch(&mut plugin, br#"{"method":"echo","params":{"x":1}}"#);
        assert_eq!(
            serde_json::from_slice::<Value>(&response).unwrap(),
            json!({ "result": { "params": { "x": 1 }, "calls": 1 } })
        );
        let response = dispatch(&mut plugin, br#"{"method":"other"}"#);
        assert_eq!(
            serde_json::from_slice::<Value>(&response).unwrap()["error"]["code"],
            "not_found"
        );
        let response = dispatch(&mut plugin, b"not json");
        assert_eq!(
            serde_json::from_slice::<Value>(&response).unwrap()["error"]["code"],
            "invalid"
        );
    }
}
