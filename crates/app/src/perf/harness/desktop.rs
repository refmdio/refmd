//! Opt-in stdin/stdout JSON-RPC performance harness for the native Desktop
//! client (`--features perf-harness-desktop` + `REFMD_PERF_HARNESS=1`).
//!
//! Connects to the **REAL ephemeral Phoenix + PostgreSQL server** via standard
//! OAuth 2.0 + PKCE + DPoP (`SignIn::begin` on first boot, `session::resume` on
//! subsequent `cold_boot` restarts) so Desktop and Web execute under genuine
//! apples-to-apples server/WebSocket/HTTP parity!

use std::cell::RefCell;
use std::io::{BufRead as _, Write as _};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use futures::StreamExt as _;
use futures::channel::mpsc::unbounded;
use gpui_kit::*;
use refmd_engine::Engine;
use refmd_engine::keystore::FileKeyStorage;
use refmd_engine::session::{Paths, Profile, Server, SessionOptions, SignIn, auth, resume};
use refmd_engine::store::{DatabaseKey, Store};
use refmd_engine::testing::LocalServer;
use serde_json::{Value, json};

use super::{handle_command, next_frame, now_ms, settle_ui, wait_until};
use crate::desktop::backend::Backend;
use crate::desktop::workbench::Workbench;

fn epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn load_or_create_key(dir: &Path) -> DatabaseKey {
    let key_path = dir.join("perf_db.key");
    if let Ok(bytes) = std::fs::read(&key_path)
        && bytes.len() == 32
    {
        let mut arr = [0u8; 32];
        arr.copy_from_slice(&bytes);
        return DatabaseKey::from_bytes(arr);
    }
    let key = DatabaseKey::generate().expect("generate db key");
    std::fs::create_dir_all(dir).expect("create perf data dir");
    std::fs::write(&key_path, key.as_bytes()).expect("write perf key");
    key
}

fn write_reply(val: &Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{val}");
    let _ = out.flush();
}

#[cfg(target_os = "linux")]
fn read_process_memory() -> Option<(u64, u64)> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let mut rss = 0u64;
    let mut hwm = 0u64;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:")
            && let Some(kib) = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse::<u64>().ok())
        {
            rss = kib * 1024;
        }
        if let Some(rest) = line.strip_prefix("VmHWM:")
            && let Some(kib) = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse::<u64>().ok())
        {
            hwm = kib * 1024;
        }
    }
    Some((rss, hwm))
}

#[cfg(not(target_os = "linux"))]
fn read_process_memory() -> Option<(u64, u64)> {
    None
}

fn build_live_options(data_dir: &Path) -> SessionOptions {
    let paths = Paths::at(data_dir);
    let keys = FileKeyStorage::new(paths.key_directory()).expect("create FileKeyStorage");
    SessionOptions {
        keys: Arc::new(keys),
        paths,
        client: auth::DESKTOP_CLIENT,
    }
}

fn load_saved_profile(data_dir: &Path, server_url: &str) -> Option<Profile> {
    let raw = std::fs::read_to_string(data_dir.join("perf_account.txt")).ok()?;
    let id = crate::shared::ItemId::decode(raw.trim())?;
    Some(Profile {
        server: server_url.to_owned(),
        account: refmd_engine::Id(id.0),
    })
}

fn save_profile(data_dir: &Path, account: refmd_engine::Id) {
    let encoded = crate::shared::ItemId::from(account).encode();
    std::fs::write(data_dir.join("perf_account.txt"), encoded).expect("save perf account id");
}

fn connect_backend(data_dir: &Path) -> (Rc<Backend>, bool) {
    if let Ok(server_url) = std::env::var("REFMD_PERF_SERVER")
        && !server_url.trim().is_empty()
    {
        let server = Server::parse(&server_url).expect("parse REFMD_PERF_SERVER");
        let options = build_live_options(data_dir);

        // If a persisted profile exists on disk, resume directly (true cold restart!).
        if let Some(profile) = load_saved_profile(data_dir, &server.origin()) {
            let session = resume(options, &profile).expect("resume desktop perf session");
            return (Rc::new(Backend::from_session(session)), true);
        }

        // First boot: execute real OAuth2 PKCE + DPoP loopback sign-in.
        let sign_in = SignIn::begin(options, server).expect("begin OAuth sign-in");
        write_reply(&json!({ "event": "oauth_url", "url": sign_in.url() }));

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio rt for sign-in");
        let signed_in = rt
            .block_on(sign_in.finish())
            .expect("complete OAuth sign-in");
        let session = if signed_in.has_account_here() {
            signed_in.open().expect("open signed-in session")
        } else {
            let (session, _recovery) = signed_in
                .create_account_with_profile("Perf User", "Personal", Some("en"), None, epoch_ms())
                .expect("create live perf account");
            session
        };
        save_profile(data_dir, session.account());
        return (Rc::new(Backend::from_session(session)), true);
    }

    // Fallback local-only mode when REFMD_PERF_SERVER is unset (ad-hoc debugging).
    let db_path = data_dir.join("desktop.db");
    let key = load_or_create_key(data_dir);
    let mut engine =
        Engine::open(Store::open(&db_path, &key).expect("open perf db")).expect("open perf engine");
    let server = Rc::new(RefCell::new(LocalServer::default()));
    if engine.account().ok().flatten().is_none() {
        engine
            .create_account(epoch_ms())
            .expect("create perf account");
        server.borrow_mut().sync(&mut engine).expect("sync account");
    }
    let engine = Arc::new(Mutex::new(engine));
    let shared = Arc::clone(&engine);
    let backend = Rc::new(Backend::local(
        Arc::clone(&engine),
        "perf.local",
        move || {
            let _ = server.borrow_mut().sync(&mut shared.lock().unwrap());
        },
    ));
    (backend, false)
}

pub(crate) fn open(mut options: WindowOptions, cx: &mut App) {
    let boot_t0 = now_ms();
    // Pin Desktop perf window to 1200x800 (matching Web's BrowserCDP viewport).
    // On Wayland wlroots/Hyprland compositors, prefer a `Layer::Bottom`
    // LayerShell surface so tiling WMs never squeeze it below the 48rem narrow
    // layout threshold and it never steals focus; fall back to `Normal` elsewhere.
    options.window_bounds = Some(WindowBounds::Windowed(Bounds::centered(
        None,
        size(px(1200.), px(800.)),
        cx,
    )));
    options.window_min_size = Some(size(px(1200.), px(800.)));
    options.is_resizable = false;
    // The perf window is intentionally unfocused (`Layer::Bottom`,
    // `KeyboardInteractivity::None`), so disable gpui-fast's default 30fps
    // inactive-window throttle (`33_333 us`) to match full-rate 60Hz Web parity.
    options.inactive_frame_interval = None;
    #[cfg(target_os = "linux")]
    let layer_options = WindowOptions {
        kind: WindowKind::LayerShell(layer_shell::LayerShellOptions {
            namespace: "refmd-perf".into(),
            layer: layer_shell::Layer::Bottom,
            anchor: layer_shell::Anchor::empty(),
            exclusive_zone: None,
            exclusive_edge: None,
            margin: None,
            keyboard_interactivity: layer_shell::KeyboardInteractivity::None,
        }),
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(1200.), px(800.)),
            cx,
        ))),
        window_min_size: Some(size(px(1200.), px(800.))),
        is_resizable: false,
        inactive_frame_interval: None,
        ..gpui_kit::component::TitleBar::window_options()
    };
    let data_dir = std::env::var("REFMD_PERF_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir().join("refmd-desktop-perf"));
    std::fs::create_dir_all(&data_dir).expect("create REFMD_PERF_DATA_DIR");

    let (backend, live_server) = connect_backend(&data_dir);

    let (cmd_tx, mut cmd_rx) = unbounded::<Value>();
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        for line in stdin.lock().lines().map_while(Result::ok) {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(val) = serde_json::from_str::<Value>(trimmed)
                && cmd_tx.unbounded_send(val).is_err()
            {
                break;
            }
        }
        std::process::exit(0);
    });

    let backend_for_win = Rc::clone(&backend);
    let backend_fallback = Rc::clone(&backend);
    #[cfg(target_os = "linux")]
    let win_task = {
        let primary = open_window(layer_options, cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend_for_win, window, cx))
        });
        let fallback_opts = options;
        cx.spawn(async move |cx| match primary.await {
            Ok(win) => Ok(win),
            Err(_) => {
                let fb = cx.update(|cx| {
                    open_window(fallback_opts, cx, |window, cx| {
                        cx.new(|cx| Workbench::new(backend_fallback, window, cx))
                    })
                });
                fb.await
            }
        })
    };
    #[cfg(not(target_os = "linux"))]
    let win_task = {
        let _ = backend_fallback;
        open_window(options, cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend_for_win, window, cx))
        })
    };

    cx.spawn(async move |cx| {
        let (any_handle, workbench) = win_task.await.expect("open perf window");
        next_frame(any_handle, cx).await;

        // Wait until live session reaches Online status before signalling ready!
        if live_server {
            wait_until(30_000, cx, |cx| {
                cx.update(|cx| workbench.read(cx).perf_is_online())
            })
            .await
            .expect("desktop perf session did not reach Online");
        }

        // If persisted workspace & active doc exist (cold boot restart), wait
        // until lists, active document, and all async settle tasks finish!
        let has_existing_docs = cx.update(|cx| workbench.read(cx).selected_workspace().is_some());
        if has_existing_docs {
            let _ = wait_until(30_000, cx, |cx| {
                cx.update(|cx| {
                    let wb = workbench.read(cx);
                    let ed_ready = wb.editor().is_none_or(|e| !e.read(cx).is_pending());
                    wb.perf_documents_loaded() && ed_ready
                })
            })
            .await;
            let _ = settle_ui(any_handle, cx, 15_000).await;
        }

        let boot_ms = (now_ms() - boot_t0).max(0.0);
        let db_objects = backend
            .engine()
            .store()
            .connection()
            .query_row("SELECT count(*) FROM objects", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap_or(0);
        write_reply(&json!({
            "event": "ready",
            "boot_ms": boot_ms,
            "live_server": live_server,
            "db_objects": db_objects,
        }));

        while let Some(msg) = cmd_rx.next().await {
            let id = msg.get("id").cloned().unwrap_or(Value::Null);
            let cmd = msg.get("cmd").and_then(Value::as_str).unwrap_or("");
            match cmd {
                "memory" => match read_process_memory() {
                    Some((rss, hwm)) => write_reply(&json!({
                        "id": id,
                        "ok": true,
                        "result": {
                            "rss_bytes": rss,
                            "hwm_bytes": hwm,
                            "memory_scope": "os_process_vmhwm"
                        }
                    })),
                    None => write_reply(&json!({
                        "id": id,
                        "ok": false,
                        "error": "process memory inspection unsupported on this OS"
                    })),
                },
                "db_stats" => {
                    let objects: i64 = backend
                        .engine()
                        .store()
                        .connection()
                        .query_row("SELECT count(*) FROM objects", [], |r| r.get(0))
                        .unwrap_or(0);
                    let outbox: i64 = backend
                        .engine()
                        .store()
                        .connection()
                        .query_row("SELECT count(*) FROM outbox", [], |r| r.get(0))
                        .unwrap_or(0);
                    write_reply(&json!({
                        "id": id,
                        "ok": true,
                        "result": { "db_objects": objects, "outbox_pending": outbox }
                    }));
                }
                "quit" => {
                    write_reply(&json!({ "id": id, "ok": true, "result": {} }));
                    std::process::exit(0);
                }
                _ => match handle_command(any_handle, &workbench, &msg, cx).await {
                    Ok(result) => write_reply(&json!({ "id": id, "ok": true, "result": result })),
                    Err(error) => write_reply(&json!({ "id": id, "ok": false, "error": error })),
                },
            }
        }
    })
    .detach();
}
