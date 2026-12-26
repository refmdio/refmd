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

/// Threshold above which `raf_wait_ms` (`t_raf - t_mut`) or `raf_period_ms`
/// (`t_raf - prev_t_raf`, the inter-VSync period anchored to the preceding
/// frame's `rAF` start) indicates a missed 60Hz VSync or a pre-`rAF`
/// main-thread stall (one 60Hz period is 16.67ms ± ~2ms rAF jitter; a missed
/// VSync is `>= 2 * 16.67ms = 33.33ms`).
///
/// Checking BOTH `raf_wait_ms > 25.0` AND `raf_period_ms > 25.0` (rather than
/// `total_vsync_ms = t_done - t0`) avoids false positives when waking from idle
/// while closing both VSync-slip blind spots:
/// - a slow mutation (e.g. 12ms) pushing `t_raf` from `VSync_{k+1}` to
///   `VSync_{k+2}` (~33.3ms `raf_period_ms` even if `raf_wait_ms` is ~15ms), and
/// - a 17–24ms pre-`rAF` main-thread stall pushing `raf_period_ms` over 25ms.
pub(crate) const VSYNC_MISS_THRESHOLD_MS: f64 = 25.0;

#[derive(Clone, Copy, Debug)]
pub(crate) struct FrameTiming {
    pub t_raf: f64,
    pub mutate_ms: f64,
    pub raf_wait_ms: f64,
    pub raf_period_ms: Option<f64>,
    pub draw_present_ms: f64,
    pub total_vsync_ms: f64,
    pub effective_ms: f64,
}

impl FrameTiming {
    pub(crate) fn from_timestamps(
        t0: f64,
        t_mut: f64,
        t_raf: f64,
        t_done: f64,
        prev_t_raf: Option<f64>,
    ) -> Self {
        let mutate_ms = (t_mut - t0).max(0.0);
        let raf_wait_ms = (t_raf - t_mut).max(0.0);
        let raf_period_ms = prev_t_raf.map(|prev| (t_raf - prev).max(0.0));
        let draw_present_ms = (t_done - t_raf).max(0.0);
        let work_ms = mutate_ms + draw_present_ms;
        let total_vsync_ms = (t_done - t0).max(0.0);
        let dropped_vsync = raf_wait_ms > VSYNC_MISS_THRESHOLD_MS
            || raf_period_ms.is_some_and(|p| p > VSYNC_MISS_THRESHOLD_MS);
        let effective_ms = if dropped_vsync {
            work_ms
                .max(total_vsync_ms)
                .max(raf_period_ms.unwrap_or(0.0))
        } else {
            work_ms
        };
        Self {
            t_raf,
            mutate_ms,
            raf_wait_ms,
            raf_period_ms,
            draw_present_ms,
            total_vsync_ms,
            effective_ms,
        }
    }

    pub(crate) fn work_ms(&self) -> f64 {
        self.mutate_ms + self.draw_present_ms
    }

    pub(crate) fn dropped_vsync(&self) -> bool {
        self.raf_wait_ms > VSYNC_MISS_THRESHOLD_MS
            || self
                .raf_period_ms
                .is_some_and(|p| p > VSYNC_MISS_THRESHOLD_MS)
    }
}

/// Computes the `p`-th percentile (`p` in `0.0..=1.0`) of `samples` using
/// Hyndman & Fan type-7 linear interpolation via `refmd_perf_support::quantile`.
pub(crate) fn percentile(samples: &[f64], p: f64) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    let mut sorted = samples.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    refmd_perf_support::quantile(&sorted, p)
}

/// Waits for ONE real window frame to be presented (identical on Desktop & Web).
pub(crate) async fn next_frame(any_handle: AnyWindowHandle, cx: &mut AsyncApp) {
    let _ = next_frame_timed(any_handle, cx).await;
}

/// Waits for ONE real window frame to be presented and returns `(t_raf, t_done)`
/// timestamps (identical on Desktop & Web) to construct [`FrameTiming`].
///
/// ### Why naive `now_ms() - t0` across back-to-back `next_frame()` calls is invalid on 60Hz displays
/// In a loop executing `[mutate -> next_frame()]` back-to-back on a 60Hz display:
/// - Iteration `k` completes at `VSync_k + draw_k`, so `t0_{k+1} = VSync_k + draw_k`.
/// - Iteration `k+1` completes at `VSync_{k+1} + draw_{k+1}`.
/// - Therefore `t_done - t0 = (VSync_{k+1} - VSync_k) + (draw_{k+1} - draw_k) ≈ 16.67ms ± 1.5ms`.
///
/// `draw()` cancels out completely whenever `mutate + draw < 16.67ms`, so naive
/// wall time merely measures 60Hz display/rAF cadence jitter (~17.5–18.5ms p95
/// even for an empty 0.1ms frame).
///
/// ### How `next_frame_timed` measures true frame work without hiding stalls
/// Inside `gpui-fast`'s `on_request_frame`, `window.on_next_frame` callbacks run
/// synchronously immediately BEFORE `window.draw(cx) + window.present()`, and
/// the awaiting foreground task resumes immediately AFTER `on_request_frame`
/// finishes `draw + present`. Thus:
/// - `t_raf` marks the start of `window.draw(cx) + window.present()`.
/// - `t_done` marks completion of `draw + present`.
/// - `work_ms = mutate_ms + (t_done - t_raf)` captures true UI-thread frame cost.
/// - If `raf_wait_ms = t_raf - t_mut > VSYNC_MISS_THRESHOLD_MS` (25.0ms) OR
///   `raf_period_ms = t_raf - prev_t_raf > VSYNC_MISS_THRESHOLD_MS` (25.0ms),
///   [`FrameTiming::effective_ms`] escalates to
///   `work_ms.max(total_vsync_ms).max(raf_period_ms)` so any genuinely missed
///   60Hz VSync (`>= 33.3ms`), VSync-slipping slow mutation, or pre-`rAF`
///   main-thread stall is NEVER hidden and immediately fails the 16.67ms target.
pub(crate) async fn next_frame_timed(any_handle: AnyWindowHandle, cx: &mut AsyncApp) -> (f64, f64) {
    let (tx, rx) = futures::channel::oneshot::channel::<f64>();
    let _ = any_handle.update(cx, |_, window, _| {
        // Do NOT call `window.refresh()` here: `window.on_next_frame` already
        // schedules & wakes the platform frame loop, whereas `window.refresh()`
        // sets `window.refreshing = true` which disables `gpui-fast`'s retained
        // view caching, scroll layers, and layout splicing (forcing a full
        // from-scratch window rebuild that never happens during real typing or
        // scrolling).
        window.on_next_frame(move |_, _| {
            let _ = tx.send(now_ms());
        });
    });
    let t_raf = rx.await.unwrap_or_else(|_| now_ms());
    let t_done = now_ms();
    (t_raf, t_done)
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

#[cfg(test)]
mod tests {
    use super::percentile;

    #[test]
    fn percentile_matches_perf_support_quantile() {
        let samples: [f64; 4] = [40.0, 10.0, 30.0, 20.0];
        let mut sorted = samples.to_vec();
        sorted.sort_by(|a, b| a.total_cmp(b));
        for q in [0.0, 0.25, 0.50, 0.75, 0.95, 1.0] {
            let expected = refmd_perf_support::quantile(&sorted, q);
            assert!((percentile(&samples, q) - expected).abs() < 1e-12);
        }
        assert_eq!(percentile(&[], 0.50), 0.0);
    }
}
