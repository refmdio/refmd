//! Sandboxed JavaScript / TypeScript plugin runtime for RefMD.
//!
//! Compile this crate to `wasm32-wasip1` (`--release`) to produce a reusable
//! base `.wasm` module (`refmd-js-runtime.wasm`). Plugin authors bundle their
//! TypeScript/JavaScript into `dist/bundle.js` (e.g., via `esbuild`) and pack
//! `manifest.json`, `locales/`, and `dist/bundle.js` (as the `refmd-script`
//! custom section) into a single `.wasm` using `refmd plugin pack --script` or
//! `@refmdio/plugin-sdk`'s `refmd-pack`.
//!
//! At runtime (both Desktop Wasmtime and Web Worker), the runtime loads the
//! plugin's own verified `refmd-script` source via the `runtime.script` host
//! call, evaluates it in Boa, and forwards every `refmd_handle` request to
//! `globalThis.__refmd_handle(method, params)`.

use boa_engine::object::ObjectInitializer;
use boa_engine::property::Attribute;
use boa_engine::{
    Context, JsArgs, JsNativeError, JsResult, JsString, JsValue, NativeFunction, Source, js_string,
};
use refmd_plugin_sdk::{Error, Plugin, call};
use serde_json::{Value, json};

#[derive(Default)]
struct JsRuntime {
    context: Option<Context>,
}

impl JsRuntime {
    fn ensure_context(&mut self) -> Result<&mut Context, Error> {
        if self.context.is_none() {
            let mut ctx = Context::default();
            install_globals(&mut ctx).map_err(|e| Error::failed(format!("JS init error: {e}")))?;

            let script_resp: Value = call("runtime.script", &Value::Null)?;
            let source = script_resp
                .get("source")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    Error::invalid(
                        "no embedded refmd-script custom section found; pack with --script",
                    )
                })?;

            ctx.eval(Source::from_bytes(source)).map_err(|e| {
                eprintln!("[js-runtime] script evaluation failed: {e}");
                Error::failed(format!("JS eval error: {e}"))
            })?;
            let _ = ctx.run_jobs();
            self.context = Some(ctx);
        }
        Ok(self.context.as_mut().expect("context initialized"))
    }
}

impl Plugin for JsRuntime {
    fn handle(&mut self, method: &str, params: Value) -> Result<Value, Error> {
        let ctx = self.ensure_context()?;
        let global = ctx.global_object();
        let handler_val = global
            .get(js_string!("__refmd_handle"), ctx)
            .map_err(|e| Error::failed(format!("failed to read __refmd_handle: {e}")))?;
        let Some(handler_obj) = handler_val.as_object() else {
            return Err(Error::failed(
                "globalThis.__refmd_handle must be a function",
            ));
        };
        if !handler_obj.is_callable() {
            return Err(Error::failed("globalThis.__refmd_handle is not callable"));
        }

        let js_method = JsValue::from(JsString::from(method));
        let js_params = JsValue::from_json(&params, ctx)
            .map_err(|e| Error::invalid(format!("failed to convert params to JS: {e}")))?;

        let result = handler_obj
            .call(&JsValue::undefined(), &[js_method, js_params], ctx)
            .map_err(|e| {
                eprintln!("[js-runtime] {method} threw: {e}");
                Error::failed(e.to_string())
            })?;
        let _ = ctx.run_jobs();

        if result.is_undefined() || result.is_null() {
            return Ok(Value::Null);
        }

        match result.to_json(ctx) {
            Ok(Some(json_val)) => Ok(json_val),
            Ok(None) => Ok(Value::Null),
            Err(e) => Err(Error::failed(format!(
                "failed to serialize JS return value to JSON: {e}"
            ))),
        }
    }
}

fn install_globals(ctx: &mut Context) -> JsResult<()> {
    let refmd_obj = ObjectInitializer::new(ctx)
        .function(
            NativeFunction::from_fn_ptr(js_refmd_call),
            js_string!("call"),
            2,
        )
        .function(
            NativeFunction::from_fn_ptr(js_console_log),
            js_string!("log"),
            1,
        )
        .build();
    ctx.register_global_property(js_string!("RefMD"), refmd_obj, Attribute::all())?;

    let console_obj = ObjectInitializer::new(ctx)
        .function(
            NativeFunction::from_fn_ptr(js_console_log),
            js_string!("log"),
            1,
        )
        .function(
            NativeFunction::from_fn_ptr(js_console_log),
            js_string!("info"),
            1,
        )
        .function(
            NativeFunction::from_fn_ptr(js_console_warn),
            js_string!("warn"),
            1,
        )
        .function(
            NativeFunction::from_fn_ptr(js_console_error),
            js_string!("error"),
            1,
        )
        .build();
    ctx.register_global_property(js_string!("console"), console_obj, Attribute::all())?;
    Ok(())
}

fn js_refmd_call(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let method = args
        .get_or_undefined(0)
        .to_string(ctx)?
        .to_std_string_escaped();
    let params_val = args.get_or_undefined(1);
    let params = if params_val.is_undefined() || params_val.is_null() {
        json!({})
    } else {
        params_val.to_json(ctx)?.unwrap_or(Value::Null)
    };
    match call::<_, Value>(&method, &params) {
        Ok(value) => JsValue::from_json(&value, ctx),
        Err(err) => Err(JsNativeError::error()
            .with_message(format!("[{}] {}", err.code, err.message))
            .into()),
    }
}

fn format_args(args: &[JsValue], ctx: &mut Context) -> String {
    let mut parts = Vec::with_capacity(args.len());
    for arg in args {
        match arg.to_string(ctx) {
            Ok(s) => parts.push(s.to_std_string_escaped()),
            Err(_) => parts.push("[unprintable]".to_owned()),
        }
    }
    parts.join(" ")
}

fn js_console_log(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    eprintln!("{}", format_args(args, ctx));
    Ok(JsValue::undefined())
}

fn js_console_warn(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    eprintln!("[warn] {}", format_args(args, ctx));
    Ok(JsValue::undefined())
}

fn js_console_error(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    eprintln!("[error] {}", format_args(args, ctx));
    Ok(JsValue::undefined())
}

refmd_plugin_sdk::plugin!(crate::JsRuntime);
