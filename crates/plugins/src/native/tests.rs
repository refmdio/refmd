//! Tests of the native runtime with modules written in the text format.

use std::time::Duration;

use serde_json::{Value, json};

use super::*;
use crate::capability::{Capability, Grants};
use crate::dispatch::Services;

const MANIFEST: &str = r#"{\"id\": \"org.example.forward\", \"name\": \"Forward\", \"version\": \"1.0.0\", \"publisher\": \"Example\", \"format\": 1, \"capabilities\": [\"notifications\"]}"#;

/// A plugin that forwards each request to the host and returns the host's
/// response, with a bump allocator.
fn forwarding_plugin(body: &str) -> Vec<u8> {
    wat::parse_str(format!(
        r#"(module
          (import "refmd" "call" (func $call (param i32 i32) (result i64)))
          (memory (export "memory") 1)
          (global $next (mut i32) (i32.const 1024))
          (func (export "refmd_alloc") (param $size i32) (result i32)
            (local $pointer i32)
            global.get $next
            local.set $pointer
            global.get $next
            local.get $size
            i32.add
            global.set $next
            (block
              (loop
                global.get $next
                memory.size
                i32.const 65536
                i32.mul
                i32.le_u
                br_if 1
                i32.const 1
                memory.grow
                i32.const -1
                i32.eq
                if
                  unreachable
                end
                br 0))
            local.get $pointer)
          (func (export "refmd_dealloc") (param i32 i32))
          (func (export "refmd_handle") (param $pointer i32) (param $length i32) (result i64)
            {body})
          (@custom "refmd-plugin" "{MANIFEST}"))"#
    ))
    .unwrap()
}

#[derive(Default)]
struct Recorder {
    notifications: Vec<Value>,
    /// How long each notification takes, standing for a slow host function.
    delay: Duration,
}

impl Services for Recorder {
    fn engine(&mut self, method: &str, params: &Value) -> Result<Value, PluginError> {
        Ok(match method {
            "documents.list" => Value::Array(vec![]),
            "document.get" => json!({ "document": params["document"], "text": "# Notes" }),
            _ => Value::Null,
        })
    }
    fn fetch(&mut self, _: &Value) -> Result<Value, PluginError> {
        Ok(json!({ "status": 200 }))
    }
    fn notify(&mut self, _: &str, message: &Value) -> Result<Value, PluginError> {
        std::thread::sleep(self.delay);
        self.notifications.push(message.clone());
        Ok(json!("shown"))
    }
}

fn forward() -> &'static str {
    "local.get $pointer\n local.get $length\n call $call"
}

#[test]
fn requests_reach_the_host_only_with_the_granted_capability() {
    let runtime = Runtime::new().unwrap();
    let plugin = runtime.load(&forwarding_plugin(forward())).unwrap();
    assert_eq!(plugin.manifest.id, "org.example.forward");

    let grants = Grants([Capability::Notifications].into());
    let mut instance = Instance::new(&runtime, &plugin, grants, Recorder::default()).unwrap();
    let shown = instance
        .request(
            "notify",
            json!({ "text": "hello" }),
            vec![],
            Duration::from_secs(2),
        )
        .unwrap();
    assert_eq!(shown, json!("shown"));
    assert_eq!(
        instance.services().notifications,
        vec![json!({ "text": "hello" })]
    );

    let denied = instance.request(
        "network.fetch",
        json!({ "url": "https://example.com/" }),
        vec![],
        Duration::from_secs(2),
    );
    assert!(
        denied
            .unwrap_err()
            .message
            .contains("network:https://example.com is not granted")
    );

    // A document given in the request reaches the engine, which decides
    // what the plugin reads (`refmd_engine::plugin_host`).
    let given = instance.request(
        "document.get",
        json!({ "document": "d1" }),
        vec!["d1".into()],
        Duration::from_secs(2),
    );
    assert_eq!(given.unwrap()["text"], json!("# Notes"));
}

#[test]
fn a_plugin_that_never_returns_is_stopped() {
    let runtime = Runtime::new().unwrap();
    let plugin = runtime
        .load(&forwarding_plugin("(loop br 0) unreachable"))
        .unwrap();
    let mut instance =
        Instance::new(&runtime, &plugin, Grants::default(), Recorder::default()).unwrap();
    let started = std::time::Instant::now();
    let error = instance
        .request("render", Value::Null, vec![], Duration::from_millis(200))
        .unwrap_err();
    assert_eq!(error.code, "limit");
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[test]
fn memory_beyond_the_limit_is_refused() {
    let runtime = Runtime::new().unwrap();
    // Grow by 5,000 pages (about 312 MiB); memory.grow then returns -1.
    let plugin = runtime
        .load(&forwarding_plugin(
            "i32.const 5000\n memory.grow\n i64.extend_i32_s",
        ))
        .unwrap();
    let mut instance =
        Instance::new(&runtime, &plugin, Grants::default(), Recorder::default()).unwrap();
    // The plugin returns -1 as its "response", which is not a valid buffer.
    assert!(
        instance
            .request("render", Value::Null, vec![], Duration::from_secs(2))
            .is_err()
    );
}

#[test]
fn modules_without_a_valid_manifest_are_refused() {
    let runtime = Runtime::new().unwrap();
    let bare = wat::parse_str("(module)").unwrap();
    assert_eq!(runtime.load(&bare).err().unwrap().message, "no manifest");
}

#[test]
fn time_in_host_functions_does_not_count_against_the_limit() {
    let runtime = Runtime::new().unwrap();
    let call = "local.get $pointer\n local.get $length\n call $call\n";
    let plugin = runtime
        .load(&forwarding_plugin(&format!(
            "{call} drop\n{call} drop\n{call}"
        )))
        .unwrap();
    let grants = Grants([Capability::Notifications].into());
    let slow = Recorder {
        delay: Duration::from_millis(120),
        ..Recorder::default()
    };
    let mut instance = Instance::new(&runtime, &plugin, grants.clone(), slow).unwrap();
    let started = std::time::Instant::now();
    let shown = instance.request(
        "notify",
        json!({ "text": "slow" }),
        vec![],
        Duration::from_millis(100),
    );
    assert_eq!(shown.unwrap(), json!("shown"));
    assert!(started.elapsed() >= Duration::from_millis(360));
    assert_eq!(instance.services().notifications.len(), 3);

    // Running after a host function still counts.
    let busy = runtime
        .load(&forwarding_plugin(&format!(
            "{call} drop\n (loop br 0) unreachable"
        )))
        .unwrap();
    let slow = Recorder {
        delay: Duration::from_millis(300),
        ..Recorder::default()
    };
    let mut instance = Instance::new(&runtime, &busy, grants, slow).unwrap();
    let started = std::time::Instant::now();
    let error = instance
        .request(
            "notify",
            json!({ "text": "then spin" }),
            vec![],
            Duration::from_millis(200),
        )
        .unwrap_err();
    assert_eq!(error.code, "limit");
    assert!(started.elapsed() >= Duration::from_millis(300));
    assert!(started.elapsed() < Duration::from_secs(3));
}

#[test]
fn the_time_and_folders_are_available_to_plugins() {
    let runtime = Runtime::new().unwrap();
    let plugin = runtime.load(&forwarding_plugin(forward())).unwrap();
    let mut instance =
        Instance::new(&runtime, &plugin, Grants::default(), Recorder::default()).unwrap();
    let now = instance
        .request("time.now", Value::Null, vec![], Duration::from_secs(2))
        .unwrap();
    let expected = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    assert!(now.as_u64().unwrap().abs_diff(expected) < 10_000);

    let denied = instance
        .request("folders.list", json!({}), vec![], Duration::from_secs(2))
        .unwrap_err();
    assert!(denied.message.contains("documents:read is not granted"));
    let grants = Grants([Capability::ReadDocuments, Capability::WriteDocuments].into());
    let mut instance = Instance::new(&runtime, &plugin, grants, Recorder::default()).unwrap();
    instance
        .request("folders.list", json!({}), vec![], Duration::from_secs(2))
        .unwrap();
    let invalid = instance
        .request(
            "folder.create",
            json!({ "workspace": "w" }),
            vec![],
            Duration::from_secs(2),
        )
        .unwrap_err();
    assert!(invalid.message.contains("no title"));
}

#[test]
fn micro_wasi_supports_reactor_init_random_clock_stderr_and_blocks_fs_sockets() {
    use crate::pack::{PackInput, pack_module};
    use crate::wasi::{LogEntry, LogStream};

    // Reactor module importing Micro-WASI functions:
    // - `_initialize` writes "init-ok\n" to stderr (fd 2)
    // - `refmd_handle` checks `random_get`, `clock_time_get`, `environ_sizes_get`,
    //   `path_open` (must return EACCES=2), `sock_accept` (must return ENOSYS=52),
    //   writes "handled\n" to stderr, and returns `{"result": "wasi-ok"}`.
    let wat = r#"(module
        (import "wasi_snapshot_preview1" "random_get" (func $random_get (param i32 i32) (result i32)))
        (import "wasi_snapshot_preview1" "clock_time_get" (func $clock_time_get (param i32 i64 i32) (result i32)))
        (import "wasi_snapshot_preview1" "environ_sizes_get" (func $env_sizes (param i32 i32) (result i32)))
        (import "wasi_snapshot_preview1" "fd_write" (func $fd_write (param i32 i32 i32 i32) (result i32)))
        (import "wasi_snapshot_preview1" "path_open" (func $path_open (param i32 i32 i32 i32 i32 i64 i64 i32 i32) (result i32)))
        (import "wasi_snapshot_preview1" "sock_accept" (func $sock_accept (param i32 i32 i32) (result i32)))
        (memory (export "memory") 2)
        (data (i32.const 1024) "init-ok\n")
        (data (i32.const 1040) "handled\n")
        (data (i32.const 1056) "{\"result\":\"wasi-ok\"}")
        (data (i32.const 1088) "{\"error\":{\"message\":\"check-failed\"}}")
        (func (export "_initialize")
            ;; iov at 2048: ptr=1024, len=8
            (i32.store (i32.const 2048) (i32.const 1024))
            (i32.store (i32.const 2052) (i32.const 8))
            (drop (call $fd_write (i32.const 2) (i32.const 2048) (i32.const 1) (i32.const 2060)))
        )
        (func (export "refmd_alloc") (param i32) (result i32)
            (i32.const 4096)
        )
        (func (export "refmd_dealloc") (param i32 i32))
        (func (export "refmd_handle") (param i32 i32) (result i64)
            ;; 1. random_get(3000, 16) == 0
            (if (i32.ne (call $random_get (i32.const 3000) (i32.const 16)) (i32.const 0))
                (then (return (i64.or (i64.shl (i64.const 1088) (i64.const 32)) (i64.const 36))))
            )
            ;; 2. clock_time_get(REALTIME=0, 0, 3024) == 0 and quantized to 1_000_000 ns
            (if (i32.ne (call $clock_time_get (i32.const 0) (i64.const 0) (i32.const 3024)) (i32.const 0))
                (then (return (i64.or (i64.shl (i64.const 1088) (i64.const 32)) (i64.const 36))))
            )
            (if (i64.ne (i64.rem_u (i64.load (i32.const 3024)) (i64.const 1000000)) (i64.const 0))
                (then (return (i64.or (i64.shl (i64.const 1088) (i64.const 32)) (i64.const 36))))
            )
            ;; 3. environ_sizes_get(3040, 3044) == 0 and count == 0
            (if (i32.ne (call $env_sizes (i32.const 3040) (i32.const 3044)) (i32.const 0))
                (then (return (i64.or (i64.shl (i64.const 1088) (i64.const 32)) (i64.const 36))))
            )
            (if (i32.ne (i32.load (i32.const 3040)) (i32.const 0))
                (then (return (i64.or (i64.shl (i64.const 1088) (i64.const 32)) (i64.const 36))))
            )
            ;; 4. path_open must be denied with EACCES (2)
            (if (i32.ne (call $path_open (i32.const 3) (i32.const 0) (i32.const 1024) (i32.const 4) (i32.const 0) (i64.const 0) (i64.const 0) (i32.const 0) (i32.const 3056)) (i32.const 2))
                (then (return (i64.or (i64.shl (i64.const 1088) (i64.const 32)) (i64.const 36))))
            )
            ;; 5. sock_accept must be denied with ENOSYS (52)
            (if (i32.ne (call $sock_accept (i32.const 3) (i32.const 0) (i32.const 3060)) (i32.const 52))
                (then (return (i64.or (i64.shl (i64.const 1088) (i64.const 32)) (i64.const 36))))
            )
            ;; 6. Write "handled\n" to stderr
            (i32.store (i32.const 2048) (i32.const 1040))
            (i32.store (i32.const 2052) (i32.const 8))
            (drop (call $fd_write (i32.const 2) (i32.const 2048) (i32.const 1) (i32.const 2060)))
            (i64.or (i64.shl (i64.const 1056) (i64.const 32)) (i64.const 20))
        )
    )"#;
    let bare = wat::parse_str(wat).unwrap();
    let packed = pack_module(
        &bare,
        &PackInput {
            manifest_json: json!({
                "id": "com.example.wasi",
                "name": "WASI Test",
                "version": "0.1.0",
                "publisher": "Example",
                "description": "Tests Micro-WASI",
                "format": 1
            })
            .to_string(),
            templates: Default::default(),
            style: None,
            locales: Default::default(),
            script: None,
        },
    )
    .unwrap();
    let runtime = Runtime::new().unwrap();
    let plugin = runtime.load(&packed).unwrap();
    let mut instance =
        Instance::new(&runtime, &plugin, Grants::default(), Recorder::default()).unwrap();
    let res = instance
        .request("plugin.activate", json!({}), vec![], Duration::from_secs(2))
        .unwrap();
    assert_eq!(res, json!("wasi-ok"));
    assert_eq!(
        instance.drain_logs(),
        vec![
            LogEntry {
                stream: LogStream::Stderr,
                message: "init-ok".into(),
            },
            LogEntry {
                stream: LogStream::Stderr,
                message: "handled".into(),
            },
        ]
    );
}

#[test]
fn micro_wasi_proc_exit_traps_cleanly_without_exiting_host() {
    use crate::pack::{PackInput, pack_module};

    let wat = r#"(module
        (import "wasi_snapshot_preview1" "proc_exit" (func $exit (param i32)))
        (memory (export "memory") 1)
        (func (export "refmd_alloc") (param i32) (result i32) (i32.const 1024))
        (func (export "refmd_dealloc") (param i32 i32))
        (func (export "refmd_handle") (param i32 i32) (result i64)
            (call $exit (i32.const 42))
            (i64.const 0)
        )
    )"#;
    let packed = pack_module(
        &wat::parse_str(wat).unwrap(),
        &PackInput {
            manifest_json: json!({
                "id": "com.example.exit",
                "name": "Exit Test",
                "version": "0.1.0",
                "publisher": "Example",
                "description": "Tests proc_exit trap",
                "format": 1
            })
            .to_string(),
            templates: Default::default(),
            style: None,
            locales: Default::default(),
            script: None,
        },
    )
    .unwrap();
    let runtime = Runtime::new().unwrap();
    let plugin = runtime.load(&packed).unwrap();
    let mut instance =
        Instance::new(&runtime, &plugin, Grants::default(), Recorder::default()).unwrap();
    let err = instance
        .request("plugin.activate", json!({}), vec![], Duration::from_secs(2))
        .unwrap_err();
    assert!(
        err.message.contains("exited with status 42"),
        "got: {}",
        err.message
    );
}

#[test]
fn js_runtime_executes_embedded_refmd_script_and_captures_logs() {
    use crate::pack::{PackInput, pack_module};
    use crate::wasi::LogStream;

    let runtime_wasm_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../plugins/js-runtime/target/wasm32-wasip1/release/refmd_js_runtime.wasm");
    let Ok(base_wasm) = std::fs::read(&runtime_wasm_path) else {
        return;
    };
    let script = r#"
        globalThis.__refmd_handle = (method, params) => {
            if (method === "plugin.activate") {
                console.log("JS runtime ready!");
                return { activated: true };
            }
            if (method === "command.run") {
                const now = RefMD.call("time.now");
                RefMD.log("command ran:", params.command);
                return { ok: true, command: params.command, hasTime: typeof now === "number" };
            }
            throw new Error("unknown method: " + method);
        };
    "#;
    let packed = pack_module(
        &base_wasm,
        &PackInput {
            manifest_json: json!({
                "id": "com.example.js-smoke",
                "name": "JS Smoke",
                "version": "0.1.0",
                "publisher": "Example",
                "description": "Runs embedded JS on Boa + Micro-WASI",
                "format": 1
            })
            .to_string(),
            templates: Default::default(),
            style: None,
            locales: Default::default(),
            script: Some(script.to_owned()),
        },
    )
    .unwrap();

    let runtime = Runtime::new().unwrap();
    let plugin = runtime.load(&packed).unwrap();
    let mut instance =
        Instance::new(&runtime, &plugin, Grants::default(), Recorder::default()).unwrap();

    let act = instance
        .request("plugin.activate", json!({}), vec![], Duration::from_secs(5))
        .unwrap();
    assert_eq!(act, json!({ "activated": true }));

    let cmd = instance
        .request(
            "command.run",
            json!({ "command": "hello" }),
            vec![],
            Duration::from_secs(5),
        )
        .unwrap();
    assert_eq!(
        cmd,
        json!({ "ok": true, "command": "hello", "hasTime": true })
    );

    let logs = instance.drain_logs();
    assert!(
        logs.iter()
            .any(|l| l.stream == LogStream::Stderr && l.message.contains("JS runtime ready!")),
        "expected JS startup log, got: {logs:?}"
    );
    assert!(
        logs.iter()
            .any(|l| l.stream == LogStream::Stderr && l.message.contains("command ran: hello")),
        "expected JS command log, got: {logs:?}"
    );
}

#[test]
fn py_runtime_executes_embedded_refmd_script_and_captures_logs() {
    use crate::pack::{PackInput, pack_module};
    use crate::wasi::LogStream;

    let runtime_wasm_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../plugins/py-runtime/target/wasm32-wasip1/release/refmd_py_runtime.wasm");
    let Ok(base_wasm) = std::fs::read(&runtime_wasm_path) else {
        return;
    };
    let script = r#"
import refmd

def handle(method, params):
    if method == "plugin.activate":
        refmd.log("Python runtime ready!")
        return {"activated": True}
    if method == "command.run":
        now = refmd.call("time.now")
        refmd.log("py command:", params.get("command"))
        return {"ok": True, "command": params.get("command"), "hasTime": isinstance(now, int)}
    raise ValueError(f"unknown method: {method}")
"#;
    let packed = pack_module(
        &base_wasm,
        &PackInput {
            manifest_json: json!({
                "id": "com.example.py-smoke",
                "name": "Python Smoke",
                "version": "0.1.0",
                "publisher": "Example",
                "description": "Runs embedded Python on RustPython + Micro-WASI",
                "format": 1
            })
            .to_string(),
            templates: Default::default(),
            style: None,
            locales: Default::default(),
            script: Some(script.to_owned()),
        },
    )
    .unwrap();

    let runtime = Runtime::new().unwrap();
    let plugin = runtime.load(&packed).unwrap();
    let mut instance =
        Instance::new(&runtime, &plugin, Grants::default(), Recorder::default()).unwrap();

    let act = instance
        .request(
            "plugin.activate",
            json!({}),
            vec![],
            Duration::from_secs(10),
        )
        .unwrap();
    assert_eq!(act, json!({ "activated": true }));

    let cmd = instance
        .request(
            "command.run",
            json!({ "command": "hello" }),
            vec![],
            Duration::from_secs(10),
        )
        .unwrap();
    assert_eq!(
        cmd,
        json!({ "ok": true, "command": "hello", "hasTime": true })
    );

    let logs = instance.drain_logs();
    assert!(
        logs.iter()
            .any(|l| l.stream == LogStream::Stderr && l.message.contains("Python runtime ready!")),
        "expected Python startup log, got: {logs:?}"
    );
    assert!(
        logs.iter()
            .any(|l| l.stream == LogStream::Stderr && l.message.contains("py command: hello")),
        "expected Python command log, got: {logs:?}"
    );
}
