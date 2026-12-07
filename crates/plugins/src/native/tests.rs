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
    fn documents_list(&mut self, _: Option<&str>) -> Result<Value, PluginError> {
        Ok(Value::Array(vec![]))
    }
    fn document_create(&mut self, _: &Value) -> Result<Value, PluginError> {
        Ok(Value::Null)
    }
    fn document_get(&mut self, document: &str) -> Result<Value, PluginError> {
        Ok(json!({ "document": document, "text": "# Notes" }))
    }
    fn document_edit(&mut self, _: &str, _: &Value) -> Result<Value, PluginError> {
        Ok(Value::Null)
    }
    fn data_get(&mut self, _: &str, _: &Value) -> Result<Value, PluginError> {
        Ok(Value::Null)
    }
    fn data_set(&mut self, _: &str, _: &Value, _: &Value) -> Result<Value, PluginError> {
        Ok(Value::Null)
    }
    fn fetch(&mut self, _: &Value) -> Result<Value, PluginError> {
        Ok(json!({ "status": 200 }))
    }
    fn credential_get(&mut self, _: &str, _: &str) -> Result<Value, PluginError> {
        Ok(Value::Null)
    }
    fn credential_set(&mut self, _: &str, _: &str, _: Option<&str>) -> Result<Value, PluginError> {
        Ok(Value::Null)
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

    // A document given in the request is readable without documents:read.
    let given = instance.request(
        "document.get",
        json!({ "document": "d1" }),
        vec!["d1".into()],
        Duration::from_secs(2),
    );
    assert_eq!(given.unwrap()["text"], json!("# Notes"));
    let other = instance.request(
        "document.get",
        json!({ "document": "d2" }),
        vec!["d1".into()],
        Duration::from_secs(2),
    );
    assert!(other.is_err());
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
    let missing = instance
        .request("folders.list", json!({}), vec![], Duration::from_secs(2))
        .unwrap_err();
    assert!(missing.message.contains("does not list folders"));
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
