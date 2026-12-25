//! State & Settle Contract enforcement for Layer 3 E2E benchmarks.
//!
//! Refuses to run or report metrics unless the live UI actually satisfies the
//! declared workload contract (real expanded/painted tree rows, multiple
//! workspaces, enabled plugins, zero unindexed docs, zero in-flight RPCs) and
//! emits unfakeable runtime evidence for metric `meta`.

use gpui_kit::*;
use serde_json::{Value, json};

use super::{next_frame, settle_ui};
use crate::perf::track;
use crate::shared::workbench::{Hooks, Workbench};

/// Verifies that `LeftView::Files` is visible and that `KeyboardTree::render()`
/// actually painted rows in the very last frame.
///
/// Separates `expanded_tree_rows` (logical visible tree rows) from
/// `painted_tree_rows` (actual `render_row` calls), so future list
/// virtualization never breaks the contract while collapsed/hidden trees FAIL.
pub(super) async fn verify_tree_painted<B: Hooks>(
    any_handle: AnyWindowHandle,
    workbench: &Entity<Workbench<B>>,
    min_expanded_rows: usize,
    cx: &mut AsyncApp,
) -> Result<(usize, usize), String> {
    let left_visible = cx.update(|cx| workbench.read(cx).perf_left_files_visible());
    if !left_visible {
        return Err(
            "State Contract FAIL: LeftView::Files is hidden or another left view is active".into(),
        );
    }

    track::reset_tree_paint();
    let _ = any_handle.update(cx, |_, window, cx| {
        workbench.update(cx, |_, cx| cx.notify());
        window.refresh();
    });
    // Wait two animation ticks so frame 1 completes full render+paint of
    // `KeyboardTree::render()` before reading `last_tree_paint()`.
    next_frame(any_handle, cx).await;
    next_frame(any_handle, cx).await;

    let (expanded, painted) = track::last_tree_paint();
    if expanded < min_expanded_rows {
        let diag = any_handle
            .update(cx, |_, window, cx| {
                let wb = workbench.read(cx);
                format!(
                    "viewport={:?} narrow={} docs={} open_folders={} left_open={}",
                    window.viewport_size(),
                    wb.shell.narrow,
                    wb.documents().len(),
                    wb.document_tree.read(cx).open.len(),
                    wb.shell.left_open
                )
            })
            .unwrap_or_else(|e| format!("diag_err={e}"));
        return Err(format!(
            "State Contract FAIL: expanded_tree_rows={expanded} < required {min_expanded_rows} ({diag})"
        ));
    }
    let min_painted = expanded.min(15);
    if painted < min_painted {
        return Err(format!(
            "State Contract FAIL: painted_tree_rows={painted} < required {min_painted} (expanded={expanded})"
        ));
    }
    Ok((expanded, painted))
}

/// Expands all folders in the active workspace and verifies tree paint contract.
pub(super) async fn expand_and_verify_tree<B: Hooks>(
    any_handle: AnyWindowHandle,
    workbench: &Entity<Workbench<B>>,
    msg: &Value,
    cx: &mut AsyncApp,
) -> Result<Value, String> {
    let min_expanded = msg["min_expanded_rows"].as_u64().unwrap_or(1) as usize;
    let folders_expanded = any_handle
        .update(cx, |_, _, cx| {
            workbench.update(cx, |wb, cx| wb.perf_expand_all_folders(cx))
        })
        .unwrap_or(0);
    let _ = settle_ui(any_handle, cx, 10_000).await?;
    let (expanded, painted) = verify_tree_painted(any_handle, workbench, min_expanded, cx).await?;
    Ok(json!({
        "folders_expanded": folders_expanded,
        "expanded_tree_rows": expanded,
        "painted_tree_rows": painted,
    }))
}

/// Enforces the full State & Settle Contract and returns verifiable evidence
/// to embed into snapshot `meta`.
pub(super) async fn verify_state_contract<B: Hooks>(
    any_handle: AnyWindowHandle,
    workbench: &Entity<Workbench<B>>,
    msg: &Value,
    cx: &mut AsyncApp,
) -> Result<Value, String> {
    let min_workspaces = msg["min_workspaces"].as_u64().unwrap_or(3) as usize;
    let min_expanded_rows = msg["min_expanded_rows"].as_u64().unwrap_or(200) as usize;
    let min_enabled_plugins = msg["min_enabled_plugins"].as_u64().unwrap_or(3) as usize;
    let require_online = msg["require_online"].as_bool().unwrap_or(true);

    let (rpcs_done, in_flight) = settle_ui(any_handle, cx, 20_000).await?;
    if in_flight != 0 {
        return Err(format!(
            "Settle Contract FAIL: in_flight_rpcs={in_flight} (expected 0)"
        ));
    }

    // Trigger a live backend search so `backend.unindexed_documents()` is
    // freshly populated (especially on Web where it comes from `Call::Search`).
    let backend = cx.update(|cx| workbench.read(cx).perf_backend().clone());
    let _ = backend.search("encryption audit".to_owned()).await;
    let _ = settle_ui(any_handle, cx, 10_000).await?;

    let (expanded, painted) =
        verify_tree_painted(any_handle, workbench, min_expanded_rows, cx).await?;

    let (ws_count, doc_count, online, unindexed, enabled_plugins, narrow, viewport) = any_handle
        .update(cx, |_, window, cx| {
            let wb = workbench.read(cx);
            let vp = window.viewport_size();
            (
                wb.workspaces().len(),
                wb.documents().len(),
                wb.perf_is_online(),
                wb.perf_unindexed_count(),
                wb.perf_enabled_plugins_info(),
                wb.shell.narrow,
                (
                    f32::from(vp.width).round() as u32,
                    f32::from(vp.height).round() as u32,
                ),
            )
        })
        .map_err(|e| format!("verify_state_contract window read failed: {e}"))?;

    if narrow {
        return Err(format!(
            "State Contract FAIL: client entered narrow/mobile layout (viewport={}x{})",
            viewport.0, viewport.1
        ));
    }
    if require_online && !online {
        return Err("State Contract FAIL: client is not online".into());
    }
    if ws_count < min_workspaces {
        return Err(format!(
            "State Contract FAIL: workspaces={ws_count} < required {min_workspaces}"
        ));
    }
    if enabled_plugins.len() < min_enabled_plugins {
        return Err(format!(
            "State Contract FAIL: enabled_plugins={} ({enabled_plugins:?}) < required {min_enabled_plugins}",
            enabled_plugins.len()
        ));
    }
    if unindexed != 0 {
        return Err(format!(
            "State Contract FAIL: unindexed_documents={unindexed} (expected 0)"
        ));
    }

    Ok(json!({
        "workspaces": ws_count,
        "active_docs": doc_count,
        "viewport_w": viewport.0,
        "viewport_h": viewport.1,
        "expanded_tree_rows": expanded,
        "painted_tree_rows": painted,
        "enabled_plugins": enabled_plugins.len(),
        "enabled_plugin_ids": enabled_plugins,
        "rendered_plugins": track::rendered_plugins(),
        "unindexed_documents": unindexed,
        "in_flight_rpcs": in_flight,
        "settle_rpcs_completed": rpcs_done,
        "online": online,
    }))
}
