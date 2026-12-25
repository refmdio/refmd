//! Shared Layer 3 (`L3_e2e`) in-app performance command engine, State/Settle
//! contract enforcement, and deterministic scenario driver used identically by
//! Desktop (`harness::desktop`) and Web (`harness::web`).
//!
//! Compiled ONLY under `#[cfg(feature = "perf-harness")]` (0 bytes in prod).

#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

use gpui_kit::*;
use serde_json::{Value, json};

use crate::perf::track;
use crate::shared::workbench::{Hooks, Workbench};

mod contract;
#[cfg(all(feature = "perf-harness-desktop", not(target_arch = "wasm32")))]
pub(crate) mod desktop;
mod editor;
mod seed;
mod ui_flows;
#[cfg(all(feature = "perf-harness-web", target_arch = "wasm32"))]
pub(crate) mod web;

/// High-resolution monotonic clock in milliseconds on BOTH Desktop & Web.
pub(crate) fn now_ms() -> f64 {
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(win) = web_sys::window()
            && let Some(perf) = win.performance()
        {
            return perf.now();
        }
        js_sys::Date::now()
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        use std::sync::OnceLock;
        use std::time::Instant;
        static ORIGIN: OnceLock<Instant> = OnceLock::new();
        let origin = ORIGIN.get_or_init(Instant::now);
        origin.elapsed().as_secs_f64() * 1000.0
    }
}

pub(crate) async fn sleep_ms(ms: u64, cx: &mut AsyncApp) {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = cx;
        let promise = js_sys::Promise::new(&mut |resolve, _| {
            if let Some(win) = web_sys::window() {
                let _ =
                    win.set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, ms as i32);
            }
        });
        let _ = wasm_bindgen_futures::JsFuture::from(promise).await;
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        cx.background_executor()
            .timer(Duration::from_millis(ms))
            .await;
    }
}

/// Waits for ONE real window frame to be presented (identical on Desktop & Web).
pub(crate) async fn next_frame(any_handle: AnyWindowHandle, cx: &mut AsyncApp) {
    let (tx, rx) = futures::channel::oneshot::channel::<()>();
    let _ = any_handle.update(cx, |_, window, _| {
        window.on_next_frame(move |_, _| {
            let _ = tx.send(());
        });
        window.refresh();
    });
    let _ = rx.await;
}

/// Polls `pred` up to `timeout_ms` ms, yielding briefly between checks.
pub(crate) async fn wait_until<F>(
    timeout_ms: u64,
    cx: &mut AsyncApp,
    mut pred: F,
) -> Result<(), String>
where
    F: FnMut(&mut AsyncApp) -> bool,
{
    let deadline = now_ms() + timeout_ms as f64;
    while now_ms() < deadline {
        if pred(cx) {
            return Ok(());
        }
        sleep_ms(4, cx).await;
    }
    Err(format!(
        "timed out after {timeout_ms}ms waiting for condition"
    ))
}

/// Unified generation Settle contract helper:
/// 1. Waits 1 real frame so lazy-mounted views (e.g. `PluginSettingsHostView`)
///    execute `render()` and dispatch their async RPCs.
/// 2. Waits until `track::in_flight() == 0`, then waits 1 more frame to confirm
///    no follow-up chained RPCs were fired by the settled state.
///
/// Returns `(rpcs_completed_during_settle, in_flight_remaining)`.
pub(crate) async fn settle_ui(
    any_handle: AnyWindowHandle,
    cx: &mut AsyncApp,
    timeout_ms: u64,
) -> Result<(u64, usize), String> {
    let completed_before = track::completed();
    next_frame(any_handle, cx).await;

    let deadline = now_ms() + timeout_ms as f64;
    loop {
        if track::in_flight() == 0 {
            next_frame(any_handle, cx).await;
            if track::in_flight() == 0 {
                let done = track::completed().saturating_sub(completed_before);
                return Ok((done, 0));
            }
        }
        if now_ms() >= deadline {
            return Err(format!(
                "settle_ui timed out after {timeout_ms}ms with in_flight_rpcs={}",
                track::in_flight()
            ));
        }
        sleep_ms(4, cx).await;
    }
}

/// Inspects current `Workbench` readiness and rendered bytes.
pub(crate) fn workbench_status<B: Hooks>(wb: &Entity<Workbench<B>>, cx: &App) -> Value {
    let w = wb.read(cx);
    let active_doc = w.editor().map(|e| e.read(cx).resource().encode());
    let pending = w.editor().is_some_and(|e| e.read(cx).is_pending());
    let rendered_bytes = w
        .active_tab()
        .and_then(|t| t.rendered.as_ref())
        .map(|r| r.read(cx).text().len())
        .unwrap_or(0);
    let (expanded_tree_rows, painted_tree_rows) = track::last_tree_paint();
    json!({
        "online": w.perf_is_online(),
        "documents_loaded": w.perf_documents_loaded(),
        "doc_count": w.documents().len(),
        "workspace_count": w.workspaces().len(),
        "workspace": w.selected_workspace().map(|id| id.encode()),
        "active_doc": active_doc,
        "pending": pending,
        "rendered_bytes": rendered_bytes,
        "expanded_tree_rows": expanded_tree_rows,
        "painted_tree_rows": painted_tree_rows,
        "in_flight_rpcs": track::in_flight(),
        "enabled_plugins": w.perf_enabled_plugins_info(),
        "rendered_plugins": track::rendered_plugins(),
    })
}

/// Dispatches ONE JSON command identically for Desktop & Web drivers.
pub(crate) async fn handle_command<B: Hooks>(
    any_handle: AnyWindowHandle,
    workbench: &Entity<Workbench<B>>,
    msg: &Value,
    cx: &mut AsyncApp,
) -> Result<Value, String> {
    let cmd = msg.get("cmd").and_then(Value::as_str).unwrap_or("");
    match cmd {
        "status" => Ok(cx.update(|cx| workbench_status(workbench, cx))),
        "seed_workspace" => seed::seed_workspace(any_handle, workbench, msg, cx).await,
        "expand_tree" => contract::expand_and_verify_tree(any_handle, workbench, msg, cx).await,
        "verify_state" => contract::verify_state_contract(any_handle, workbench, msg, cx).await,
        "open_cached" => editor::open_cached(any_handle, workbench, msg, cx).await,
        "measure_typing" => editor::measure_typing(any_handle, workbench, msg, cx).await,
        "measure_burst_typing" => {
            editor::measure_burst_typing(any_handle, workbench, msg, cx).await
        }
        "measure_scroll" => editor::measure_scroll(any_handle, workbench, msg, cx).await,
        "measure_mode_sweep" => editor::measure_mode_sweep(any_handle, workbench, msg, cx).await,
        "measure_document_crud" => {
            editor::measure_document_crud(any_handle, workbench, msg, cx).await
        }
        "measure_workspace_switch" => {
            ui_flows::measure_workspace_switch(any_handle, workbench, msg, cx).await
        }
        "measure_search" => ui_flows::measure_search(any_handle, workbench, msg, cx).await,
        "measure_sidebar_sweep" => {
            ui_flows::measure_sidebar_sweep(any_handle, workbench, msg, cx).await
        }
        "measure_settings_cold_and_warm" => {
            ui_flows::measure_settings_cold_and_warm(any_handle, workbench, msg, cx).await
        }
        "measure_workspace_dialog_cold_and_warm" => {
            ui_flows::measure_workspace_dialog_cold_and_warm(any_handle, workbench, msg, cx).await
        }
        "measure_overlays_sweep" => {
            ui_flows::measure_overlays_sweep(any_handle, workbench, msg, cx).await
        }
        other => Err(format!("unknown perf harness cmd: {other}")),
    }
}
