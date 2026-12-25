//! Editor, typing (single + sustained burst), scroll, mode sweep, and document
//! CRUD scenarios shared identically across Desktop and Web E2E.

use gpui_kit::*;
use serde_json::{Value, json};

use super::seed::{KIND_MARKDOWN, wait_for_doc_ready};
use super::{next_frame, now_ms, settle_ui, sleep_ms, wait_until};
use crate::shared::ItemId;
use crate::shared::layout::Mode;
use crate::shared::rendered_markdown::LiveUnitKind;
use crate::shared::workbench::{Hooks, Workbench};

/// Ensures an active RenderedEditor paragraph block is focused and returns
/// `(rendered_editor, document_editor)`.
async fn focus_paragraph_unit<B: Hooks>(
    any_handle: AnyWindowHandle,
    workbench: &Entity<Workbench<B>>,
    cx: &mut AsyncApp,
) -> Result<
    (
        Entity<crate::shared::rendered::RenderedEditor<B>>,
        Entity<crate::shared::editor::DocumentEditor<B>>,
    ),
    String,
> {
    let (rendered, editor) = cx.update(|cx| {
        let wb = workbench.read(cx);
        let tab = wb.active_tab().ok_or("no active tab")?;
        let r = tab.rendered.clone().ok_or("no rendered editor")?;
        Ok::<_, String>((r, tab.editor.clone()))
    })?;

    let target_unit = cx.update(|cx| {
        rendered
            .read(cx)
            .units()
            .iter()
            .position(|u| matches!(u.kind, LiveUnitKind::Paragraph))
            .unwrap_or(2)
    });

    let _ = any_handle.update(cx, |_, window, cx| {
        rendered.update(cx, |r, cx| r.edit_unit(target_unit, true, window, cx));
    });
    next_frame(any_handle, cx).await;
    Ok((rendered, editor))
}

async fn drain_save_cooldown<B: Hooks>(
    editor: &Entity<crate::shared::editor::DocumentEditor<B>>,
    cx: &mut AsyncApp,
) -> Result<(), String> {
    sleep_ms(100, cx).await;
    wait_until(10_000, cx, |cx| {
        cx.update(|cx| !editor.read(cx).is_save_in_flight())
    })
    .await
}

pub(super) async fn open_cached<B: Hooks>(
    any_handle: AnyWindowHandle,
    workbench: &Entity<Workbench<B>>,
    msg: &Value,
    cx: &mut AsyncApp,
) -> Result<Value, String> {
    let target_s = msg["resource"].as_str().unwrap_or("");
    let other_s = msg["other_resource"].as_str().unwrap_or("");
    let min_bytes = msg["min_bytes"].as_u64().unwrap_or(10_000) as usize;
    let iterations = msg["iterations"].as_u64().unwrap_or(20) as usize;

    let target = ItemId::decode(target_s).ok_or("invalid resource")?;
    let other = ItemId::decode(other_s).ok_or("invalid other_resource")?;

    let mut samples = Vec::with_capacity(iterations);
    for i in 0..(iterations + 3) {
        let _ = any_handle.update(cx, |_, window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.perf_close_all_tabs(window, cx);
                wb.open_document(other, window, cx);
            });
        });
        wait_for_doc_ready(workbench, other, 10, cx).await?;
        let _ = settle_ui(any_handle, cx, 10_000).await?;

        let open_count = cx.update(|cx| workbench.read(cx).editing.open.len());
        if open_count != 1 {
            return Err(format!(
                "open_cached precondition failed: expected 1 open tab, got {open_count}"
            ));
        }

        let t0 = now_ms();
        let _ = any_handle.update(cx, |_, window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.perf_close_all_tabs(window, cx);
                wb.open_document(target, window, cx);
            });
        });
        wait_for_doc_ready(workbench, target, min_bytes, cx).await?;
        let _ = settle_ui(any_handle, cx, 10_000).await?;
        let elapsed = (now_ms() - t0).max(0.0);

        if i >= 3 {
            samples.push(elapsed);
        }
    }

    Ok(json!({ "samples_ms": samples }))
}

pub(super) async fn measure_typing<B: Hooks>(
    any_handle: AnyWindowHandle,
    workbench: &Entity<Workbench<B>>,
    msg: &Value,
    cx: &mut AsyncApp,
) -> Result<Value, String> {
    let iterations = msg["iterations"].as_u64().unwrap_or(20) as usize;
    let (rendered, editor) = focus_paragraph_unit(any_handle, workbench, cx).await?;

    let mut samples = Vec::with_capacity(iterations);
    for i in 0..(iterations + 3) {
        drain_save_cooldown(&editor, cx).await?;
        let prev_len = cx.update(|cx| rendered.read(cx).text().len());

        let t0 = now_ms();
        let _ = any_handle.update(cx, |_, window, cx| {
            let input = rendered.read(cx).input().clone();
            input.update(cx, |state, cx| {
                let mut v = state.value().to_string();
                v.push('a');
                state.set_value(v, window, cx);
            });
            rendered.update(cx, |r, cx| r.input_changed(window, cx));
        });
        wait_until(15_000, cx, |cx| {
            cx.update(|cx| {
                let ed = editor.read(cx);
                rendered.read(cx).text().len() == prev_len + 1
                    && !ed.is_save_in_flight()
                    && ed.synced_text_len() == prev_len + 1
            })
        })
        .await?;
        next_frame(any_handle, cx).await;
        let elapsed = (now_ms() - t0).max(0.0);

        if i >= 3 {
            samples.push(elapsed);
        }
    }

    Ok(json!({ "samples_ms": samples }))
}

/// Sustained rapid typing burst WITHOUT draining the 80ms save debounce
/// cooldown between keystrokes — measures real rapid typing cadence, save
/// debounce contention, and per-keystroke frame time.
pub(super) async fn measure_burst_typing<B: Hooks>(
    any_handle: AnyWindowHandle,
    workbench: &Entity<Workbench<B>>,
    msg: &Value,
    cx: &mut AsyncApp,
) -> Result<Value, String> {
    let keys = msg["keys"]
        .as_u64()
        .or_else(|| msg["iterations"].as_u64())
        .unwrap_or(20) as usize;
    let (rendered, editor) = focus_paragraph_unit(any_handle, workbench, cx).await?;
    drain_save_cooldown(&editor, cx).await?;

    // Warmup 3 rapid keys
    for _ in 0..3 {
        let _ = any_handle.update(cx, |_, window, cx| {
            let input = rendered.read(cx).input().clone();
            input.update(cx, |state, cx| {
                let mut v = state.value().to_string();
                v.push('w');
                state.set_value(v, window, cx);
            });
            rendered.update(cx, |r, cx| r.input_changed(window, cx));
        });
        next_frame(any_handle, cx).await;
    }
    drain_save_cooldown(&editor, cx).await?;

    let start_len = cx.update(|cx| rendered.read(cx).text().len());
    let mut samples = Vec::with_capacity(keys);
    for _ in 0..keys {
        let t0 = now_ms();
        let _ = any_handle.update(cx, |_, window, cx| {
            let input = rendered.read(cx).input().clone();
            input.update(cx, |state, cx| {
                let mut v = state.value().to_string();
                v.push('b');
                state.set_value(v, window, cx);
            });
            rendered.update(cx, |r, cx| r.input_changed(window, cx));
        });
        next_frame(any_handle, cx).await;
        samples.push((now_ms() - t0).max(0.0));
    }

    // Verify all burst keystrokes actually persisted after final save settles.
    wait_until(15_000, cx, |cx| {
        cx.update(|cx| {
            let ed = editor.read(cx);
            rendered.read(cx).text().len() == start_len + keys
                && !ed.is_save_in_flight()
                && ed.synced_text_len() == start_len + keys
        })
    })
    .await?;

    let over_16ms = samples.iter().filter(|&&v| v > 16.67).count();
    Ok(json!({
        "samples_ms": samples,
        "burst_keys": keys,
        "dropped_frames_16ms": over_16ms,
    }))
}

pub(super) async fn measure_scroll<B: Hooks>(
    any_handle: AnyWindowHandle,
    workbench: &Entity<Workbench<B>>,
    msg: &Value,
    cx: &mut AsyncApp,
) -> Result<Value, String> {
    let iterations = msg["iterations"].as_u64().unwrap_or(20) as usize;
    let step_px = msg["step_px"].as_f64().unwrap_or(240.0) as f32;

    let rendered = cx.update(|cx| {
        workbench
            .read(cx)
            .active_tab()
            .and_then(|t| t.rendered.clone())
            .ok_or_else(|| "no active rendered editor".to_owned())
    })?;

    for _ in 0..3 {
        let _ = any_handle.update(cx, |_, _, cx| {
            let _ = rendered.update(cx, |r, cx| r.scroll_by_pixels(step_px, cx));
        });
        next_frame(any_handle, cx).await;
    }

    let mut samples = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let prev_y = cx.update(|cx| rendered.read(cx).scroll_offset_y());
        let t0 = now_ms();
        let moved = any_handle
            .update(cx, |_, _, cx| {
                rendered.update(cx, |r, cx| r.scroll_by_pixels(step_px, cx))
            })
            .unwrap_or(false);
        next_frame(any_handle, cx).await;
        let elapsed = (now_ms() - t0).max(0.0);
        let next_y = cx.update(|cx| rendered.read(cx).scroll_offset_y());
        if !moved || (next_y - prev_y).abs() < 0.5 {
            return Err(format!(
                "scroll step did not move viewport (prev_y={prev_y}, next_y={next_y})"
            ));
        }
        samples.push(elapsed);
    }

    Ok(json!({ "samples_ms": samples }))
}

pub(super) async fn measure_mode_sweep<B: Hooks>(
    any_handle: AnyWindowHandle,
    workbench: &Entity<Workbench<B>>,
    msg: &Value,
    cx: &mut AsyncApp,
) -> Result<Value, String> {
    let iterations = msg["iterations"].as_u64().unwrap_or(10) as usize;
    let modes = [Mode::Source, Mode::Preview, Mode::Rendered];

    for mode in modes {
        let _ = any_handle.update(cx, |_, window, cx| {
            workbench.update(cx, |wb, cx| wb.set_mode(mode, window, cx));
        });
        let _ = settle_ui(any_handle, cx, 10_000).await?;
    }

    let mut samples = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let t0 = now_ms();
        for mode in modes {
            let _ = any_handle.update(cx, |_, window, cx| {
                workbench.update(cx, |wb, cx| wb.set_mode(mode, window, cx));
            });
            let _ = settle_ui(any_handle, cx, 10_000).await?;
        }
        samples.push((now_ms() - t0).max(0.0));
    }

    Ok(json!({ "samples_ms": samples, "modes_swept": modes.len() }))
}

pub(super) async fn measure_document_crud<B: Hooks>(
    any_handle: AnyWindowHandle,
    workbench: &Entity<Workbench<B>>,
    msg: &Value,
    cx: &mut AsyncApp,
) -> Result<Value, String> {
    let ws = ItemId::decode(msg["workspace"].as_str().unwrap_or("")).ok_or("invalid workspace")?;
    let folder = ItemId::decode(msg["folder"].as_str().unwrap_or("")).ok_or("invalid folder")?;
    let iterations = msg["iterations"].as_u64().unwrap_or(10) as usize;
    let backend = cx.update(|cx| workbench.read(cx).perf_backend().clone());

    let mut samples = Vec::with_capacity(iterations);
    for i in 0..(iterations + 2) {
        let t0 = now_ms();
        let doc = backend
            .create_document(
                ws,
                format!("CRUD Temp {i}"),
                KIND_MARKDOWN.to_owned(),
                Some(folder),
            )
            .await
            .map_err(|e| format!("crud create: {e}"))?;
        backend
            .set_text(
                ws,
                doc,
                format!("# CRUD Temp {i}\n\nLifecycle edit body {i}.\n"),
            )
            .await
            .map_err(|e| format!("crud edit: {e}"))?;
        backend
            .rename(ws, doc, format!("CRUD Renamed {i}"))
            .await
            .map_err(|e| format!("crud rename: {e}"))?;
        backend
            .move_item(ws, doc, None)
            .await
            .map_err(|e| format!("crud move: {e}"))?;
        backend
            .trash(ws, doc)
            .await
            .map_err(|e| format!("crud trash: {e}"))?;
        backend
            .restore(ws, doc)
            .await
            .map_err(|e| format!("crud restore: {e}"))?;
        backend
            .trash(ws, doc)
            .await
            .map_err(|e| format!("crud cleanup trash: {e}"))?;
        let _ = any_handle.update(cx, |_, _, cx| {
            workbench.update(cx, |wb, cx| wb.refresh_lists(cx));
        });
        let _ = settle_ui(any_handle, cx, 10_000).await?;
        let elapsed = (now_ms() - t0).max(0.0);

        if i >= 2 {
            samples.push(elapsed);
        }
    }

    Ok(json!({ "samples_ms": samples, "ops": 6 }))
}
