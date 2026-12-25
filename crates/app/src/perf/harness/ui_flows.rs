//! Workspace switching, search (ASCII + CJK), sidebar, Settings (cold + warm +
//! full page sweep), Workspace Dialog (cold + warm + full 8+ page sweep incl.
//! plugin settings), and overlay sweeps shared identically across Desktop & Web.

use gpui_kit::component::WindowExt as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::contract::verify_tree_painted;
use super::seed::{wait_for_doc_ready, wait_for_workspace_loaded};
use super::{next_frame, now_ms, settle_ui, wait_until};
use crate::perf::track;
use crate::shared::ItemId;
use crate::shared::commands::Command;
use crate::shared::shell::{LeftView, RightView};
use crate::shared::workbench::{Hooks, Workbench};

pub(super) async fn measure_workspace_switch<B: Hooks>(
    any_handle: AnyWindowHandle,
    workbench: &Entity<Workbench<B>>,
    msg: &Value,
    cx: &mut AsyncApp,
) -> Result<Value, String> {
    let ws_a =
        ItemId::decode(msg["workspace"].as_str().unwrap_or("")).ok_or("invalid workspace")?;
    let ws_b =
        ItemId::decode(msg["workspace_b"].as_str().unwrap_or("")).ok_or("invalid workspace_b")?;
    let count_a = msg["doc_count"].as_u64().unwrap_or(10) as usize;
    let count_b = msg["doc_count_b"].as_u64().unwrap_or(10) as usize;
    let min_expanded_a = msg["min_expanded_rows"].as_u64().unwrap_or(200) as usize;
    let iterations = msg["iterations"].as_u64().unwrap_or(10) as usize;

    // Ensure ws_b folders are expanded too
    let _ = any_handle.update(cx, |_, _, cx| {
        workbench.update(cx, |wb, cx| wb.select_workspace(ws_b, cx));
    });
    wait_for_workspace_loaded(workbench, ws_b, count_b, cx).await?;
    let _ = any_handle.update(cx, |_, _, cx| {
        workbench.update(cx, |wb, cx| {
            let _ = wb.perf_expand_all_folders(cx);
        });
    });
    let _ = settle_ui(any_handle, cx, 10_000).await?;

    // Warmup 1 switch to ws_a with all folders expanded
    let _ = any_handle.update(cx, |_, _, cx| {
        workbench.update(cx, |wb, cx| wb.select_workspace(ws_a, cx));
    });
    wait_for_workspace_loaded(workbench, ws_a, count_a, cx).await?;
    let _ = any_handle.update(cx, |_, _, cx| {
        workbench.update(cx, |wb, cx| {
            let _ = wb.perf_expand_all_folders(cx);
        });
    });
    let _ = settle_ui(any_handle, cx, 10_000).await?;
    let (expanded_a, painted_a) =
        verify_tree_painted(any_handle, workbench, min_expanded_a, cx).await?;

    let mut samples = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let _ = any_handle.update(cx, |_, _, cx| {
            workbench.update(cx, |wb, cx| wb.select_workspace(ws_b, cx));
        });
        wait_for_workspace_loaded(workbench, ws_b, count_b, cx).await?;
        let _ = settle_ui(any_handle, cx, 10_000).await?;

        let t0 = now_ms();
        let _ = any_handle.update(cx, |_, _, cx| {
            workbench.update(cx, |wb, cx| wb.select_workspace(ws_a, cx));
        });
        wait_for_workspace_loaded(workbench, ws_a, count_a, cx).await?;
        let _ = settle_ui(any_handle, cx, 10_000).await?;
        samples.push((now_ms() - t0).max(0.0));
    }

    Ok(json!({
        "samples_ms": samples,
        "docs_a": count_a,
        "docs_b": count_b,
        "expanded_tree_rows": expanded_a,
        "painted_tree_rows": painted_a,
    }))
}

pub(super) async fn measure_search<B: Hooks>(
    any_handle: AnyWindowHandle,
    workbench: &Entity<Workbench<B>>,
    msg: &Value,
    cx: &mut AsyncApp,
) -> Result<Value, String> {
    let other_s = msg["other_resource"].as_str().unwrap_or("");
    let large_s = msg["large_resource"].as_str().unwrap_or("");
    let large_bytes = msg["large_bytes"].as_u64().unwrap_or(1024) as usize;
    let query_a = msg["query_a"]
        .as_str()
        .unwrap_or("encryption audit")
        .to_owned();
    let query_b = msg["query_b"].as_str().unwrap_or("暗号化検索").to_owned();
    let iterations = msg["iterations"].as_u64().unwrap_or(20) as usize;

    if let Some(other_id) = ItemId::decode(other_s) {
        let _ = any_handle.update(cx, |_, window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.open_document(other_id, window, cx);
                wb.focus_search(window, cx);
            });
        });
        wait_for_doc_ready(workbench, other_id, 10, cx).await?;
    } else {
        let _ = any_handle.update(cx, |_, window, cx| {
            workbench.update(cx, |wb, cx| wb.focus_search(window, cx));
        });
    }
    let _ = settle_ui(any_handle, cx, 10_000).await?;

    let mut samples = Vec::with_capacity(iterations);
    let mut hits_a = 0usize;
    let mut hits_b = 0usize;
    for i in 0..(iterations + 3) {
        let _ = any_handle.update(cx, |_, window, cx| {
            let search_input = workbench.read(cx).search.clone();
            search_input.update(cx, |inp, cx| inp.set_value(String::new(), window, cx));
            workbench.update(cx, |wb, cx| wb.update_results(cx));
        });
        wait_until(5_000, cx, |cx| {
            cx.update(|cx| workbench.read(cx).perf_results_len() == 0)
        })
        .await?;
        let _ = settle_ui(any_handle, cx, 10_000).await?;

        let is_a = i % 2 == 0;
        let q = if is_a {
            query_a.clone()
        } else {
            query_b.clone()
        };

        let t0 = now_ms();
        let _ = any_handle.update(cx, |_, window, cx| {
            let search_input = workbench.read(cx).search.clone();
            search_input.update(cx, |inp, cx| inp.set_value(q, window, cx));
            workbench.update(cx, |wb, cx| wb.update_results(cx));
        });
        wait_until(15_000, cx, |cx| {
            cx.update(|cx| workbench.read(cx).perf_results_len() > 0)
        })
        .await?;
        let _ = settle_ui(any_handle, cx, 10_000).await?;
        let elapsed = (now_ms() - t0).max(0.0);

        let hits = cx.update(|cx| workbench.read(cx).perf_results_len());
        if hits == 0 {
            return Err(format!("measure_search produced 0 hits for query #{i}"));
        }
        if is_a {
            hits_a = hits;
        } else {
            hits_b = hits;
        }
        if i >= 3 {
            samples.push(elapsed);
        }
    }

    // Restore LeftView::Files AND re-open `large_doc` so subsequent scenarios
    // (especially `measure_sidebar_sweep` -> Outline / Links / Comments) run
    // against the populated 80/100 KiB note rather than the tiny `other_doc`.
    let _ = any_handle.update(cx, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.show_left_view(LeftView::Files, cx);
            if let Some(large_id) = ItemId::decode(large_s) {
                wb.open_document(large_id, window, cx);
            }
        });
    });
    if let Some(large_id) = ItemId::decode(large_s) {
        wait_for_doc_ready(workbench, large_id, large_bytes, cx).await?;
    }
    let _ = settle_ui(any_handle, cx, 10_000).await?;

    Ok(json!({
        "samples_ms": samples,
        "hits": hits_a,
        "hits_cjk": hits_b,
    }))
}

pub(super) async fn measure_sidebar_sweep<B: Hooks>(
    any_handle: AnyWindowHandle,
    workbench: &Entity<Workbench<B>>,
    msg: &Value,
    cx: &mut AsyncApp,
) -> Result<Value, String> {
    let iterations = msg["iterations"].as_u64().unwrap_or(10) as usize;
    let left_views = [LeftView::Search, LeftView::Bookmarks, LeftView::Files];
    let right_views = [RightView::Outline, RightView::Links, RightView::Comments];

    for lv in left_views {
        let _ = any_handle.update(cx, |_, _, cx| {
            workbench.update(cx, |wb, cx| wb.show_left_view(lv, cx));
        });
        let _ = settle_ui(any_handle, cx, 10_000).await?;
    }
    for rv in right_views {
        let _ = any_handle.update(cx, |_, _, cx| {
            workbench.update(cx, |wb, cx| wb.show_right_view(rv, cx));
        });
        let _ = settle_ui(any_handle, cx, 10_000).await?;
    }

    let mut samples = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let t0 = now_ms();
        for lv in left_views {
            let _ = any_handle.update(cx, |_, _, cx| {
                workbench.update(cx, |wb, cx| wb.show_left_view(lv, cx));
            });
            let _ = settle_ui(any_handle, cx, 10_000).await?;
        }
        for rv in right_views {
            let _ = any_handle.update(cx, |_, _, cx| {
                workbench.update(cx, |wb, cx| wb.show_right_view(rv, cx));
            });
            let _ = settle_ui(any_handle, cx, 10_000).await?;
        }
        samples.push((now_ms() - t0).max(0.0));
    }

    Ok(json!({
        "samples_ms": samples,
        "views_swept": left_views.len() + right_views.len(),
    }))
}

/// Measures:
/// 1. True **COLD** Settings dialog open (cached panels cleared first, awaits
///    full `settle_ui` until ALL AccountPanel + PluginsPanel RPCs settle!).
/// 2. **WARM** Settings dialog reopen (cached panels reused, still awaits
///    `settle_ui` for every `refresh()` RPC!).
/// 3. Dynamic sweep of EVERY registered Settings page (awaiting `settle_ui` on
///    every page, including `feature:daily-notes`, `feature:templates`, `feature:git-sync`).
pub(super) async fn measure_settings_cold_and_warm<B: Hooks>(
    any_handle: AnyWindowHandle,
    workbench: &Entity<Workbench<B>>,
    msg: &Value,
    cx: &mut AsyncApp,
) -> Result<Value, String> {
    let warm_iters = msg["warm_iterations"].as_u64().unwrap_or(10) as usize;
    let sweep_iters = msg["sweep_iterations"].as_u64().unwrap_or(5) as usize;

    // 1. TRUE COLD OPEN (3 fresh cold opens with cached panels cleared each time)
    let mut cold_samples = Vec::with_capacity(3);
    let mut cold_rpcs = 0u64;
    for _ in 0..3 {
        let _ = any_handle.update(cx, |_, _, cx| {
            workbench.update(cx, |wb, _| wb.perf_clear_cached_panels());
        });
        let _ = settle_ui(any_handle, cx, 10_000).await?;

        let t0 = now_ms();
        let _ = any_handle.update(cx, |_, window, cx| {
            workbench.update(cx, |wb, cx| {
                let _ = wb.open_settings(None, window, cx);
            });
        });
        let (rpcs, in_flight) = settle_ui(any_handle, cx, 20_000).await?;
        let elapsed = (now_ms() - t0).max(0.0);
        if in_flight != 0 {
            return Err(format!("cold settings open left in_flight={in_flight}"));
        }
        let is_open = any_handle
            .update(cx, |_, window, cx| {
                window.has_active_dialog(cx) && workbench.read(cx).perf_settings_open()
            })
            .unwrap_or(false);
        if !is_open {
            return Err("open_settings did not mount settings dialog".into());
        }
        cold_rpcs = rpcs;
        cold_samples.push(elapsed);
        close_settings_and_wait(any_handle, workbench, cx).await?;
    }

    // 2. WARM REOPEN (2 warmups + warm_iters measured, awaiting settle_ui each time)
    let mut warm_samples = Vec::with_capacity(warm_iters);
    let mut warm_rpcs = 0u64;
    for i in 0..(warm_iters + 2) {
        let t0 = now_ms();
        let _ = any_handle.update(cx, |_, window, cx| {
            workbench.update(cx, |wb, cx| {
                let _ = wb.open_settings(None, window, cx);
            });
        });
        let (rpcs, in_flight) = settle_ui(any_handle, cx, 20_000).await?;
        let elapsed = (now_ms() - t0).max(0.0);
        if in_flight != 0 {
            return Err(format!("warm settings open left in_flight={in_flight}"));
        }
        if i >= 2 {
            warm_rpcs = rpcs;
            warm_samples.push(elapsed);
        }
        close_settings_and_wait(any_handle, workbench, cx).await?;
    }

    // 3. DYNAMIC ALL-PAGES SWEEP (awaiting settle_ui on EVERY page)
    let _ = any_handle.update(cx, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            let _ = wb.open_settings(None, window, cx);
        });
    });
    let _ = settle_ui(any_handle, cx, 20_000).await?;

    let settings_view = cx
        .update(|cx| workbench.read(cx).perf_settings_view())
        .ok_or("settings dialog not mounted for page sweep")?;
    let page_ids: Vec<String> = cx
        .update(|cx| settings_view.read(cx).page_ids())
        .into_iter()
        .map(|s| s.to_string())
        .collect();
    if page_ids.len() < 7 {
        return Err(format!(
            "settings page sweep expected >= 7 pages (incl. enabled features), got {}: {page_ids:?}",
            page_ids.len()
        ));
    }

    // Warmup sweep
    for id_str in &page_ids {
        let _ = any_handle.update(cx, |_, _, cx| {
            settings_view.update(cx, |pv, cx| {
                let _ = pv.select(id_str, cx);
            });
        });
        let _ = settle_ui(any_handle, cx, 15_000).await?;
    }

    let mut sweep_samples = Vec::with_capacity(sweep_iters);
    for _ in 0..sweep_iters {
        let t0 = now_ms();
        for id_str in &page_ids {
            let _ = any_handle.update(cx, |_, _, cx| {
                settings_view.update(cx, |pv, cx| {
                    let _ = pv.select(id_str, cx);
                });
            });
            let _ = settle_ui(any_handle, cx, 15_000).await?;
        }
        sweep_samples.push((now_ms() - t0).max(0.0));
    }

    drop(settings_view);
    close_settings_and_wait(any_handle, workbench, cx).await?;

    Ok(json!({
        "cold_open_samples_ms": cold_samples,
        "warm_open_samples_ms": warm_samples,
        "sweep_samples_ms": sweep_samples,
        "cold_rpcs_completed": cold_rpcs,
        "warm_rpcs_completed": warm_rpcs,
        "pages_swept": page_ids.len(),
        "page_ids": page_ids,
        "in_flight_rpcs": track::in_flight(),
    }))
}

/// Measures `open_workspace_dialog` (General 5 RPCs, Members, Roles, Sharing 3 RPCs,
/// Audit, Shared Plugins, Trash, Transfer, and plugin settings e.g. `plugin:org.refmd.slides`):
/// cold open + warm reopen + full dynamic sweep of ALL workspace dialog pages.
pub(super) async fn measure_workspace_dialog_cold_and_warm<B: Hooks>(
    any_handle: AnyWindowHandle,
    workbench: &Entity<Workbench<B>>,
    msg: &Value,
    cx: &mut AsyncApp,
) -> Result<Value, String> {
    let warm_iters = msg["warm_iterations"].as_u64().unwrap_or(10) as usize;
    let sweep_iters = msg["sweep_iterations"].as_u64().unwrap_or(5) as usize;

    // 1. COLD OPEN
    let mut cold_samples = Vec::with_capacity(3);
    let mut cold_rpcs = 0u64;
    for _ in 0..3 {
        let _ = any_handle.update(cx, |_, _, cx| {
            workbench.update(cx, |wb, _| wb.perf_clear_cached_panels());
        });
        let _ = settle_ui(any_handle, cx, 10_000).await?;

        let t0 = now_ms();
        let _ = any_handle.update(cx, |_, window, cx| {
            workbench.update(cx, |wb, cx| {
                let _ = wb.open_workspace_dialog(None, window, cx);
            });
        });
        let (rpcs, in_flight) = settle_ui(any_handle, cx, 20_000).await?;
        let elapsed = (now_ms() - t0).max(0.0);
        if in_flight != 0 {
            return Err(format!("cold workspace dialog left in_flight={in_flight}"));
        }
        let is_open = any_handle
            .update(cx, |_, window, cx| {
                window.has_active_dialog(cx) && workbench.read(cx).perf_workspace_dialog_open()
            })
            .unwrap_or(false);
        if !is_open {
            return Err("open_workspace_dialog did not mount dialog".into());
        }
        cold_rpcs = rpcs;
        cold_samples.push(elapsed);
        close_workspace_dialog_and_wait(any_handle, workbench, cx).await?;
    }

    // 2. WARM REOPEN
    let mut warm_samples = Vec::with_capacity(warm_iters);
    let mut warm_rpcs = 0u64;
    for i in 0..(warm_iters + 2) {
        let t0 = now_ms();
        let _ = any_handle.update(cx, |_, window, cx| {
            workbench.update(cx, |wb, cx| {
                let _ = wb.open_workspace_dialog(None, window, cx);
            });
        });
        let (rpcs, in_flight) = settle_ui(any_handle, cx, 20_000).await?;
        let elapsed = (now_ms() - t0).max(0.0);
        if in_flight != 0 {
            return Err(format!("warm workspace dialog left in_flight={in_flight}"));
        }
        if i >= 2 {
            warm_rpcs = rpcs;
            warm_samples.push(elapsed);
        }
        close_workspace_dialog_and_wait(any_handle, workbench, cx).await?;
    }

    // 3. ALL-PAGES SWEEP (incl. Trash, Audit, Members, General, Sharing, Shared Plugins, plugin:org.refmd.slides)
    let _ = any_handle.update(cx, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            let _ = wb.open_workspace_dialog(None, window, cx);
        });
    });
    let _ = settle_ui(any_handle, cx, 20_000).await?;

    let ws_view = cx
        .update(|cx| workbench.read(cx).perf_workspace_dialog_view())
        .ok_or("workspace dialog not mounted for page sweep")?;
    let page_ids: Vec<String> = cx
        .update(|cx| ws_view.read(cx).page_ids())
        .into_iter()
        .map(|s| s.to_string())
        .collect();
    if page_ids.len() < 7 {
        return Err(format!(
            "workspace dialog expected >= 7 pages, got {}: {page_ids:?}",
            page_ids.len()
        ));
    }

    // Warmup sweep (also triggers lazy PluginSettingsHostView::render -> view.open for org.refmd.slides!)
    for id_str in &page_ids {
        let _ = any_handle.update(cx, |_, _, cx| {
            ws_view.update(cx, |pv, cx| {
                let _ = pv.select(id_str, cx);
            });
        });
        let _ = settle_ui(any_handle, cx, 20_000).await?;
    }

    let mut sweep_samples = Vec::with_capacity(sweep_iters);
    for _ in 0..sweep_iters {
        let t0 = now_ms();
        for id_str in &page_ids {
            let _ = any_handle.update(cx, |_, _, cx| {
                ws_view.update(cx, |pv, cx| {
                    let _ = pv.select(id_str, cx);
                });
            });
            let _ = settle_ui(any_handle, cx, 20_000).await?;
        }
        sweep_samples.push((now_ms() - t0).max(0.0));
    }

    drop(ws_view);
    close_workspace_dialog_and_wait(any_handle, workbench, cx).await?;

    Ok(json!({
        "cold_open_samples_ms": cold_samples,
        "warm_open_samples_ms": warm_samples,
        "sweep_samples_ms": sweep_samples,
        "cold_rpcs_completed": cold_rpcs,
        "warm_rpcs_completed": warm_rpcs,
        "pages_swept": page_ids.len(),
        "page_ids": page_ids,
        "rendered_plugins": track::rendered_plugins(),
        "in_flight_rpcs": track::in_flight(),
    }))
}

pub(super) async fn measure_overlays_sweep<B: Hooks>(
    any_handle: AnyWindowHandle,
    workbench: &Entity<Workbench<B>>,
    msg: &Value,
    cx: &mut AsyncApp,
) -> Result<Value, String> {
    let iterations = msg["iterations"].as_u64().unwrap_or(10) as usize;
    let dialog_cmds = [Command::ShowCommands, Command::GoToDocument];

    for cmd in dialog_cmds {
        let _ = any_handle.update(cx, |_, window, cx| {
            workbench.update(cx, |wb, cx| wb.run_command(cmd, window, cx));
        });
        let _ = settle_ui(any_handle, cx, 10_000).await?;
        close_any_dialog(any_handle, cx).await?;
    }
    // Warm up Graph View and close it cleanly before measuring iterations.
    let _ = any_handle.update(cx, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.run_command(Command::OpenGraphView, window, cx)
        });
    });
    let _ = settle_ui(any_handle, cx, 10_000).await?;
    let _ = any_handle.update(cx, |_, _, cx| {
        workbench.update(cx, |wb, cx| wb.perf_close_graph(cx));
    });
    let _ = settle_ui(any_handle, cx, 10_000).await?;

    let mut samples = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let t0 = now_ms();
        for cmd in dialog_cmds {
            let _ = any_handle.update(cx, |_, window, cx| {
                workbench.update(cx, |wb, cx| wb.run_command(cmd, window, cx));
            });
            let _ = settle_ui(any_handle, cx, 10_000).await?;
            let open = any_handle
                .update(cx, |_, window, cx| window.has_active_dialog(cx))
                .unwrap_or(false);
            if !open {
                return Err(format!("overlay command {cmd:?} did not open a dialog"));
            }
            close_any_dialog(any_handle, cx).await?;
        }
        let _ = any_handle.update(cx, |_, window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.run_command(Command::OpenGraphView, window, cx)
            });
        });
        let _ = settle_ui(any_handle, cx, 10_000).await?;
        samples.push((now_ms() - t0).max(0.0));
        // Close Graph View between iterations so every iteration transitions
        // cleanly from the editor to Graph View instead of reusing it open.
        let _ = any_handle.update(cx, |_, _, cx| {
            workbench.update(cx, |wb, cx| wb.perf_close_graph(cx));
        });
        let _ = settle_ui(any_handle, cx, 10_000).await?;
    }

    Ok(json!({ "samples_ms": samples, "overlays_swept": 3 }))
}

async fn close_settings_and_wait<B: Hooks>(
    any_handle: AnyWindowHandle,
    workbench: &Entity<Workbench<B>>,
    cx: &mut AsyncApp,
) -> Result<(), String> {
    let _ = any_handle.update(cx, |_, window, cx| window.close_dialog(cx));
    wait_until(5_000, cx, |cx| {
        any_handle
            .update(cx, |_, window, cx| {
                !window.has_active_dialog(cx) && !workbench.read(cx).perf_settings_open()
            })
            .unwrap_or(false)
    })
    .await?;
    next_frame(any_handle, cx).await;
    Ok(())
}

async fn close_workspace_dialog_and_wait<B: Hooks>(
    any_handle: AnyWindowHandle,
    workbench: &Entity<Workbench<B>>,
    cx: &mut AsyncApp,
) -> Result<(), String> {
    let _ = any_handle.update(cx, |_, window, cx| window.close_dialog(cx));
    wait_until(5_000, cx, |cx| {
        any_handle
            .update(cx, |_, window, cx| {
                !window.has_active_dialog(cx) && !workbench.read(cx).perf_workspace_dialog_open()
            })
            .unwrap_or(false)
    })
    .await?;
    next_frame(any_handle, cx).await;
    Ok(())
}

async fn close_any_dialog(any_handle: AnyWindowHandle, cx: &mut AsyncApp) -> Result<(), String> {
    let _ = any_handle.update(cx, |_, window, cx| window.close_dialog(cx));
    wait_until(5_000, cx, |cx| {
        any_handle
            .update(cx, |_, window, cx| !window.has_active_dialog(cx))
            .unwrap_or(false)
    })
    .await?;
    next_frame(any_handle, cx).await;
    Ok(())
}
