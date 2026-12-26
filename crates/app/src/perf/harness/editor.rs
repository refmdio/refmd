//! Editor, typing (single + sustained burst), scroll, mode sweep, and document
//! CRUD scenarios shared identically across Desktop and Web E2E.

use std::cell::RefCell;
use std::rc::Rc;

use gpui_kit::*;
use serde_json::{Value, json};

use super::seed::{KIND_MARKDOWN, wait_for_doc_ready};
use super::{
    FrameTiming, next_frame, next_frame_timed, now_ms, percentile, settle_ui, sleep_ms, wait_until,
};
use crate::shared::ItemId;
use crate::shared::editor::EditorEvent;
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
        cx.update(|cx| {
            let ed = editor.read(cx);
            !ed.is_save_in_flight() && !ed.is_save_cooldown_active()
        })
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
    let mut save_samples = Vec::with_capacity(iterations);
    let mut work_samples = Vec::with_capacity(iterations);
    let mut mutate_samples = Vec::with_capacity(iterations);
    let mut draw_samples = Vec::with_capacity(iterations);
    let mut vsync_samples = Vec::with_capacity(iterations);
    let mut dropped_vsyncs = 0usize;

    for i in 0..(iterations + 3) {
        drain_save_cooldown(&editor, cx).await?;
        // Commit one dirty alignment frame on `rendered` (without `window.refresh()`)
        // so Wayland/Chromium leaves idle and `prev_t_raf` anchors to VSync_k
        // identically to continuous typing and scrolling.
        let _ = any_handle.update(cx, |_, _, cx| {
            rendered.update(cx, |_, cx| cx.notify());
        });
        let (prev_t_raf, _) = next_frame_timed(any_handle, cx).await;
        let prev_len = cx.update(|cx| rendered.read(cx).text().len());
        let target_len = prev_len + 1;

        let (saved_tx, mut saved_rx) = futures::channel::oneshot::channel::<f64>();
        let saved_tx = Rc::new(RefCell::new(Some(saved_tx)));
        let rendered_for_sub = rendered.clone();
        let sub = cx.update(|cx| {
            let saved_tx = Rc::clone(&saved_tx);
            cx.subscribe(&editor, move |editor, event: &EditorEvent, cx| {
                if matches!(event, EditorEvent::Saved { .. }) {
                    let ed = editor.read(cx);
                    if rendered_for_sub.read(cx).text().len() == target_len
                        && !ed.is_save_in_flight()
                        && ed.synced_text_len() == target_len
                        && let Some(tx) = saved_tx.borrow_mut().take()
                    {
                        let _ = tx.send(now_ms());
                    }
                }
            })
        });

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
        let t_mut = now_ms();

        // Arm the presented frame and wait concurrently for BOTH the frame
        // presentation (`window.draw + present`) and `EditorEvent::Saved`
        // (zero `sleep_ms(4)` polling delay).
        let (frame_tx, frame_rx) = futures::channel::oneshot::channel::<f64>();
        let _ = any_handle.update(cx, |_, window, _| {
            window.on_next_frame(move |_, _| {
                let _ = frame_tx.send(now_ms());
            });
        });
        let frame_fut = async move {
            let t_raf = frame_rx.await.unwrap_or_else(|_| now_ms());
            let t_done = now_ms();
            (t_raf, t_done)
        };

        let already_saved = cx.update(|cx| {
            let ed = editor.read(cx);
            rendered.read(cx).text().len() == target_len
                && !ed.is_save_in_flight()
                && ed.synced_text_len() == target_len
        });
        let mut timeout_cx = cx.clone();
        let save_fut = async move {
            if already_saved {
                let ts = saved_rx.try_recv().ok().flatten().unwrap_or_else(now_ms);
                return Ok::<f64, String>(ts);
            }
            let timeout = async move {
                sleep_ms(15_000, &mut timeout_cx).await;
            };
            futures::pin_mut!(timeout);
            match futures::future::select(saved_rx, timeout).await {
                futures::future::Either::Left((Ok(ts), _)) => Ok(ts),
                futures::future::Either::Left((Err(_), _)) => {
                    Err("save channel dropped before EditorEvent::Saved".to_owned())
                }
                futures::future::Either::Right(((), _)) => {
                    Err("timed out after 15000ms waiting for EditorEvent::Saved".to_owned())
                }
            }
        };

        let ((t_raf, t_frame_done), save_res) = futures::future::join(frame_fut, save_fut).await;
        drop(sub);
        let t_saved = save_res?;

        let persisted = cx.update(|cx| {
            let ed = editor.read(cx);
            rendered.read(cx).text().len() == target_len
                && !ed.is_save_in_flight()
                && ed.synced_text_len() == target_len
        });
        if !persisted {
            return Err("typing save postcondition failed after EditorEvent::Saved".to_owned());
        }

        let ft = FrameTiming::from_timestamps(t0, t_mut, t_raf, t_frame_done, Some(prev_t_raf));
        let save_ms = (t_saved - t0).max(0.0);
        let effective_ms = ft.effective_ms.max(save_ms);

        if i >= 3 {
            samples.push(effective_ms);
            save_samples.push(save_ms);
            work_samples.push(ft.work_ms());
            mutate_samples.push(ft.mutate_ms);
            draw_samples.push(ft.draw_present_ms);
            vsync_samples.push(ft.total_vsync_ms);
            if ft.dropped_vsync() {
                dropped_vsyncs += 1;
            }
        }
    }

    Ok(json!({
        "samples_ms": samples,
        "save_p50_ms": percentile(&save_samples, 0.50),
        "save_p95_ms": percentile(&save_samples, 0.95),
        "mutate_p50_ms": percentile(&mutate_samples, 0.50),
        "draw_p50_ms": percentile(&draw_samples, 0.50),
        "draw_p95_ms": percentile(&draw_samples, 0.95),
        "work_p50_ms": percentile(&work_samples, 0.50),
        "work_p95_ms": percentile(&work_samples, 0.95),
        "vsync_p50_ms": percentile(&vsync_samples, 0.50),
        "vsync_p95_ms": percentile(&vsync_samples, 0.95),
        "dropped_vsyncs": dropped_vsyncs,
    }))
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
    let _ = any_handle.update(cx, |_, _, cx| {
        rendered.update(cx, |_, cx| cx.notify());
    });
    let (mut prev_t_raf, _) = next_frame_timed(any_handle, cx).await;

    let start_len = cx.update(|cx| rendered.read(cx).text().len());
    let mut samples = Vec::with_capacity(keys);
    let mut work_samples = Vec::with_capacity(keys);
    let mut vsync_samples = Vec::with_capacity(keys);
    let mut dropped_vsyncs = 0usize;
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
        let t_mut = now_ms();
        let (t_raf, t_done) = next_frame_timed(any_handle, cx).await;
        let ft = FrameTiming::from_timestamps(t0, t_mut, t_raf, t_done, Some(prev_t_raf));
        prev_t_raf = ft.t_raf;
        samples.push(ft.effective_ms);
        work_samples.push(ft.work_ms());
        vsync_samples.push(ft.total_vsync_ms);
        if ft.dropped_vsync() {
            dropped_vsyncs += 1;
        }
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
        "work_p50_ms": percentile(&work_samples, 0.50),
        "work_p95_ms": percentile(&work_samples, 0.95),
        "vsync_p50_ms": percentile(&vsync_samples, 0.50),
        "vsync_p95_ms": percentile(&vsync_samples, 0.95),
        "dropped_vsyncs": dropped_vsyncs,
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

    let mut prev_t_raf = None;
    for _ in 0..3 {
        let _ = any_handle.update(cx, |_, _, cx| {
            let _ = rendered.update(cx, |r, cx| r.scroll_by_pixels(step_px, cx));
        });
        let (t_raf, _) = next_frame_timed(any_handle, cx).await;
        prev_t_raf = Some(t_raf);
    }

    let mut samples = Vec::with_capacity(iterations);
    let mut work_samples = Vec::with_capacity(iterations);
    let mut vsync_samples = Vec::with_capacity(iterations);
    let mut dropped_vsyncs = 0usize;
    let mut worst_step: (usize, f32, f64, f64, f64, f64, f64) = (0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    for step_ix in 0..iterations {
        let prev_y = cx.update(|cx| rendered.read(cx).scroll_offset_y());
        let t0 = now_ms();
        let moved = any_handle
            .update(cx, |_, _, cx| {
                rendered.update(cx, |r, cx| r.scroll_by_pixels(step_px, cx))
            })
            .unwrap_or(false);
        let t_mut = now_ms();
        let (t_raf, t_done) = next_frame_timed(any_handle, cx).await;
        let next_y = cx.update(|cx| rendered.read(cx).scroll_offset_y());
        if !moved || (next_y - prev_y).abs() < 0.5 {
            return Err(format!(
                "scroll step did not move viewport (prev_y={prev_y}, next_y={next_y})"
            ));
        }
        let ft = FrameTiming::from_timestamps(t0, t_mut, t_raf, t_done, prev_t_raf);
        prev_t_raf = Some(ft.t_raf);
        if ft.effective_ms > worst_step.6 {
            worst_step = (
                step_ix,
                next_y,
                ft.mutate_ms,
                ft.raf_wait_ms,
                ft.raf_period_ms.unwrap_or(0.0),
                ft.draw_present_ms,
                ft.effective_ms,
            );
        }
        samples.push(ft.effective_ms);
        work_samples.push(ft.work_ms());
        vsync_samples.push(ft.total_vsync_ms);
        if ft.dropped_vsync() {
            dropped_vsyncs += 1;
        }
    }

    Ok(json!({
        "samples_ms": samples,
        "work_p50_ms": percentile(&work_samples, 0.50),
        "work_p95_ms": percentile(&work_samples, 0.95),
        "vsync_p50_ms": percentile(&vsync_samples, 0.50),
        "vsync_p95_ms": percentile(&vsync_samples, 0.95),
        "dropped_vsyncs": dropped_vsyncs,
        "worst_step": format!(
            "ix={} y={:.0} mut={:.2} raf_wait={:.2} raf_period={:.2} draw={:.2} eff={:.2}",
            worst_step.0,
            worst_step.1,
            worst_step.2,
            worst_step.3,
            worst_step.4,
            worst_step.5,
            worst_step.6
        ),
    }))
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
