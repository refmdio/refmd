//! Desktop plugin registry, RPC wait floor, and official 8-plugin HostServices
//! benchmarks. Pure Wasmtime runtime cold start lives in `crates/plugins/tests/perf.rs`.
//!
//! Run with:
//! `cargo test -p app --features desktop --release --lib perf::bench::plugins:: -- --ignored --nocapture --test-threads 1`

use std::collections::{BTreeSet, HashMap};
use std::hint::black_box;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::channel::mpsc::unbounded;
use futures::channel::oneshot;
use refmd_engine::store::{DatabaseKey, Store};
use refmd_engine::testing::LocalServer;
use refmd_engine::{Engine, Id};
use refmd_plugins::capability::Grants;
use refmd_plugins::manifest::Manifest;
use refmd_plugins::native::Instance;
use serde_json::{Value, json};

use crate::desktop::plugins::host::HostServices;
use crate::perf::bench::{emit_metric, repo_root, time};
use crate::shared::plugins::manager::{Official, PluginStore, Registry};
use crate::shared::plugins::markup;
use crate::shared::plugins::template::Templates;

mod official;

pub(super) const PLUGIN_TIME_LIMIT: Duration = Duration::from_secs(30);

pub(super) fn open_disk_engine(dir: &Path, name: &str) -> (Engine, LocalServer, Id) {
    let mut server = LocalServer::default();
    let mut eng =
        Engine::open(Store::open(&dir.join(name), &DatabaseKey::generate().unwrap()).unwrap())
            .unwrap();
    eng.create_account(1).unwrap();
    server.sync(&mut eng).unwrap();
    let ws = eng.create_workspace(name, 2).unwrap();
    server.sync(&mut eng).unwrap();
    (eng, server, ws)
}

struct MemoryPluginStore;

impl PluginStore for MemoryPluginStore {
    fn write(&self, _name: &str, _value: Option<&[u8]>) {}

    fn delete_secrets(&self, _plugin: &str) {}

    fn stop(&self, _plugin: &str) {}
}

pub(super) fn make_services(
    engine: &Arc<Mutex<Engine>>,
    workspace: Id,
    plugin_id: &str,
    types: Vec<String>,
    grants: &Grants,
    context_doc: Option<String>,
) -> HostServices {
    let (tx, _rx) = unbounded();
    let wrote = Arc::new(AtomicBool::new(false));
    let mut svc = HostServices::new(
        Arc::downgrade(engine),
        BTreeSet::from([workspace]),
        tx,
        wrote,
    )
    .for_plugin(
        plugin_id,
        types,
        grants,
        Arc::new(Mutex::new(Vec::new())),
        Arc::new(Mutex::new(Vec::new())),
        Default::default(),
    );
    if let Some(doc) = context_doc {
        svc.context.insert(doc);
    }
    svc
}

pub(super) fn render_view_response(templates: &Templates, response: &Value) -> usize {
    let Some(name) = response.get("template").and_then(Value::as_str) else {
        return 0;
    };
    let data = response.get("data").unwrap_or(&Value::Null);
    let theme = json!({ "mode": "light" });
    let html = templates
        .fill(name, data, "en", &theme)
        .expect("fill plugin template");
    let mut report = Vec::new();
    let nodes = markup::parse(&html, &mut report);
    markup::count(&nodes)
}

pub(super) fn activate_instance(inst: &mut Instance<HostServices>, grants: &Grants) {
    let capabilities: Vec<String> = grants.0.iter().cloned().map(String::from).collect();
    let _ = inst.request(
        "plugin.activate",
        json!({ "settings": {}, "grants": capabilities }),
        vec![],
        PLUGIN_TIME_LIMIT,
    );
}

#[test]
#[ignore = "perf measurement"]
fn plugins_registry_infos_bench() {
    let web_manifest = repo_root().join("priv/static/plugins/web/manifest.json");
    let mut official: Vec<Official> = Vec::new();
    let mut synthetic = false;
    if let Ok(raw) = std::fs::read(&web_manifest)
        && let Ok(parsed) = serde_json::from_slice::<Value>(&raw)
        && let Some(arr) = parsed.get("plugins").and_then(Value::as_array)
    {
        for entry in arr {
            if let Some(mval) = entry.get("manifest")
                && let Ok(manifest) = serde_json::from_value::<Manifest>(mval.clone())
            {
                let hash = entry
                    .get("sha384")
                    .and_then(Value::as_str)
                    .unwrap_or("synthetic")
                    .to_owned();
                official.push(Official {
                    manifest,
                    hash,
                    module: Some(Arc::new(Vec::new())),
                    enabled: true,
                });
            }
        }
    }
    if official.is_empty() {
        synthetic = true;
        for i in 0..8 {
            let tpl = "<div>{{ title }}</div>".repeat(900);
            let css = ".card { color: var(--fg); }\n".repeat(400);
            let mjson = json!({
                "id": format!("org.refmd.synthetic{i}"),
                "name": format!("Synthetic {i}"),
                "version": "1.0.0",
                "publisher": "RefMD",
                "format": 1,
                "capabilities": ["documents:read", "documents:write"],
                "templates": { "main": tpl },
                "style": css,
            });
            let manifest: Manifest = serde_json::from_value(mjson).unwrap();
            official.push(Official {
                manifest,
                hash: format!("synthetic-{i}"),
                module: Some(Arc::new(Vec::new())),
                enabled: true,
            });
        }
    }

    let plugin_count = official.len();
    let registry = Registry::load(
        Box::new(MemoryPluginStore),
        official,
        HashMap::new(),
        |_| None,
    );
    for _ in 0..10 {
        black_box(registry.infos());
    }
    let mut samples = Vec::with_capacity(200);
    for _ in 0..200 {
        samples.push(
            time(|| {
                let infos = black_box(registry.infos());
                assert_eq!(infos.len(), plugin_count);
            })
            .1,
        );
    }
    emit_metric(
        "plugins",
        "plugins.registry_infos",
        "Registry::infos() with all official manifests",
        samples,
        None,
        json!({"plugins": plugin_count, "synthetic": synthetic}),
    );
}

/// Deterministically measures Desktop's `desktop::plugins::wait` wake latency
/// when a worker thread delivers its reply immediately after `wait` begins
/// awaiting. With the 15ms `POLL` timer loop, every call pays a 15ms floor;
/// switching to direct `oneshot::Receiver::await` drops this to 0ms.
#[gpui_kit::test]
#[ignore = "perf measurement"]
fn plugins_desktop_rpc_wait_latency(cx: &mut gpui_kit::TestAppContext) {
    use std::cell::Cell;
    use std::rc::Rc;

    let executor = cx.background_executor.clone();
    let mut samples = Vec::with_capacity(20);
    for _ in 0..20 {
        let (tx, rx) = oneshot::channel::<Result<Value, refmd_plugins::PluginError>>();
        let bg = executor.clone();
        let done = Rc::new(Cell::new(false));
        let done_flag = Rc::clone(&done);
        let _task = cx.spawn(async move |_| {
            let res = crate::desktop::plugins::wait(rx, bg).await;
            assert!(res.is_ok());
            done_flag.set(true);
        });
        // First poll occurs before the worker finishes (parks on timer or waker).
        cx.run_until_parked();
        // Worker thread finishes and delivers reply.
        tx.send(Ok(json!({ "ok": true }))).unwrap();
        cx.run_until_parked();
        let mut waited_ms = 0u64;
        while !done.get() && waited_ms < 200 {
            cx.executor().advance_clock(Duration::from_millis(1));
            waited_ms += 1;
            cx.run_until_parked();
        }
        assert!(done.get(), "wait did not resolve within 200ms");
        samples.push(Duration::from_millis(waited_ms));
    }
    emit_metric(
        "plugins",
        "plugins.desktop_rpc_wait_floor",
        "desktop::plugins::wait() wake latency after worker reply (simulated ms)",
        samples,
        Some(2.0),
        json!({}),
    );
}
