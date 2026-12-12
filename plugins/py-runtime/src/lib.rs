//! Sandboxed Python plugin runtime for RefMD.
//!
//! Compile this crate to `wasm32-wasip1` (`--release`) to produce a reusable
//! base `.wasm` module (`refmd-py-runtime.wasm`). Plugin authors write standard
//! pure Python (`src/plugin.py`) defining `handle(method, params)` and embed it
//! into the `refmd-script` custom section via `refmd plugin pack --script` or
//! the zero-CLI `tools/pack.py`.
//!
//! At runtime (Desktop Wasmtime & Web Worker), the runtime loads the plugin's
//! own verified `refmd-script` source via the `runtime.script` host call,
//! evaluates it in RustPython, exposes the built-in `refmd` module
//! (`refmd.call(method, params=None)`, `refmd.log(*args)`), and dispatches
//! every `refmd_handle` call to `handle(method, params)`.

use refmd_plugin_sdk::{Error, Plugin, call};
use rustpython_vm::compiler::Mode;
use rustpython_vm::function::PosArgs;
use rustpython_vm::{Interpreter, PyObjectRef, PyResult, Settings, VirtualMachine, py_serde};
use serde_json::{Value, json};

struct PyState {
    interpreter: Interpreter,
    scope: rustpython_vm::scope::Scope,
}

#[derive(Default)]
struct PyRuntime {
    state: Option<PyState>,
}

impl PyRuntime {
    fn ensure_state(&mut self) -> Result<&mut PyState, Error> {
        if self.state.is_none() {
            let script_resp: Value = call("runtime.script", &Value::Null)?;
            let source = script_resp
                .get("source")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    Error::invalid(
                        "no embedded refmd-script custom section found; pack with --script",
                    )
                })?
                .to_owned();

            let mut settings = Settings::default();
            settings.isolated = true;
            settings.ignore_environment = true;

            let builder = Interpreter::builder(settings);
            let def = refmd_mod::module_def(&builder.ctx);
            let interpreter = builder.add_native_module(def).build();

            let scope = interpreter.enter(|vm| -> Result<rustpython_vm::scope::Scope, Error> {
                let scope = vm.new_scope_with_builtins();
                let code = vm
                    .compile(&source, Mode::Exec, "<refmd-plugin>".to_owned())
                    .map_err(|err| {
                        eprintln!("[py-runtime] compile error: {err}");
                        Error::failed(format!("Python compile error: {err}"))
                    })?;
                vm.run_code_obj(code, scope.clone()).map_err(|exc| {
                    let msg = format_py_exception(vm, &exc);
                    eprintln!("[py-runtime] module init failed: {msg}");
                    Error::failed(msg)
                })?;
                Ok(scope)
            })?;

            self.state = Some(PyState { interpreter, scope });
        }
        Ok(self.state.as_mut().expect("python state initialized"))
    }
}

impl Plugin for PyRuntime {
    fn handle(&mut self, method: &str, params: Value) -> Result<Value, Error> {
        let state = self.ensure_state()?;
        state.interpreter.enter(|vm| {
            let handler = state.scope.globals.get_item("handle", vm).map_err(|_| {
                Error::failed("Python plugin must define `def handle(method, params)`")
            })?;

            let py_method: PyObjectRef = vm.ctx.new_str(method).into();
            let py_params = py_serde::deserialize(vm, params).map_err(|err| {
                Error::invalid(format!("failed to convert params to Python: {err}"))
            })?;

            let py_result = handler.call((py_method, py_params), vm).map_err(|exc| {
                let msg = format_py_exception(vm, &exc);
                eprintln!("[py-runtime] {method} raised: {msg}");
                Error::failed(msg)
            })?;

            if vm.is_none(&py_result) {
                return Ok(Value::Null);
            }

            let serializer = py_serde::PyObjectSerializer::new(vm, &py_result);
            serde_json::to_value(serializer).map_err(|err| {
                Error::failed(format!(
                    "failed to serialize Python return value to JSON: {err}"
                ))
            })
        })
    }
}

fn format_py_exception(
    vm: &VirtualMachine,
    exc: &rustpython_vm::builtins::PyBaseExceptionRef,
) -> String {
    let mut out = String::new();
    let _ = vm.write_exception(&mut out, exc);
    let trimmed = out.trim();
    if trimmed.is_empty() {
        format!("{exc:?}")
    } else {
        trimmed.to_owned()
    }
}

#[rustpython_vm::pymodule(name = "refmd")]
mod refmd_mod {
    use super::*;

    #[pyfunction(name = "call")]
    fn py_refmd_call(
        method: String,
        params: rustpython_vm::function::OptionalArg<PyObjectRef>,
        vm: &VirtualMachine,
    ) -> PyResult<PyObjectRef> {
        let json_params = match params.into_option() {
            None => json!({}),
            Some(obj) if vm.is_none(&obj) => json!({}),
            Some(obj) => {
                let serializer = py_serde::PyObjectSerializer::new(vm, &obj);
                serde_json::to_value(serializer).map_err(|e| {
                    vm.new_value_error(format!("params must be JSON-serializable: {e}"))
                })?
            }
        };
        match call::<_, Value>(&method, &json_params) {
            Ok(value) => py_serde::deserialize(vm, value)
                .map_err(|e| vm.new_value_error(format!("failed to decode reply: {e}"))),
            Err(err) => Err(vm.new_runtime_error(format!("[{}] {}", err.code, err.message))),
        }
    }

    #[pyfunction(name = "log")]
    fn py_refmd_log(args: PosArgs, vm: &VirtualMachine) -> PyResult<()> {
        let values = args.into_vec();
        let mut parts = Vec::with_capacity(values.len());
        for arg in values {
            let s = arg.str(vm)?;
            parts.push(s.as_wtf8().to_string_lossy().into_owned());
        }
        eprintln!("{}", parts.join(" "));
        Ok(())
    }
}

refmd_plugin_sdk::plugin!(crate::PyRuntime);
