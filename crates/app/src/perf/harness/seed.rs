//! Realistic, non-empty multi-workspace seeding shared identically across
//! Desktop and Web E2E.
//!
//! Seeds:
//! - 3 workspaces (`PerfE2E` primary, `PerfE2E-B` secondary, `PerfE2E-C` tertiary)
//! - 5 folders in primary workspace (ALL expanded and paint-verified!)
//! - `doc_count` Markdown docs with `[[wikilink]]`, CJK text, and `#perf` tags
//! - `large_doc` (80/100 KiB) with mermaid + math blocks and `history_revisions`
//!   CRDT edits (so DB objects + HistoryPanel are genuinely populated)
//! - `trashed_count` trashed docs (so TrashView is non-empty)
//! - Comments on `large_doc` (so RightView::Comments is non-empty)
//! - Bookmarks (so LeftView::Bookmarks is non-empty)
//! - Built-in features enabled (`daily_notes`, `templates`, `git_sync`)

use gpui_kit::*;
use serde_json::{Value, json};

use super::contract::verify_tree_painted;
use super::{next_frame, now_ms, settle_ui, sleep_ms, wait_until};
use crate::shared::ItemId;
use crate::shared::layout::OpenMode;
use crate::shared::workbench::{Hooks, Workbench};

pub(super) const KIND_FOLDER: &str = "folder";
pub(super) const KIND_MARKDOWN: &str = "markdown";

async fn create_doc_ready<B: Hooks>(
    backend: &B,
    ws: ItemId,
    title: String,
    kind: String,
    parent: Option<ItemId>,
    cx: &mut AsyncApp,
) -> Result<ItemId, String> {
    let deadline = now_ms() + 15_000.0;
    loop {
        match backend
            .create_document(ws, title.clone(), kind.clone(), parent)
            .await
        {
            Ok(id) => return Ok(id),
            Err(err) if now_ms() < deadline && err.contains("isn't ready") => {
                sleep_ms(40, cx).await;
            }
            Err(err) => return Err(err),
        }
    }
}

async fn set_text_ready<B: Hooks>(
    backend: &B,
    ws: ItemId,
    doc: ItemId,
    text: String,
    cx: &mut AsyncApp,
) -> Result<(), String> {
    let deadline = now_ms() + 15_000.0;
    loop {
        match backend.set_text(ws, doc, text.clone()).await {
            Ok(()) => return Ok(()),
            Err(err) if now_ms() < deadline && err.contains("isn't ready") => {
                sleep_ms(40, cx).await;
            }
            Err(err) => return Err(err),
        }
    }
}

pub(super) async fn seed_workspace<B: Hooks>(
    any_handle: AnyWindowHandle,
    workbench: &Entity<Workbench<B>>,
    msg: &Value,
    cx: &mut AsyncApp,
) -> Result<Value, String> {
    let doc_count = msg["doc_count"].as_u64().unwrap_or(200) as usize;
    let secondary_docs = msg["secondary_doc_count"].as_u64().unwrap_or(40) as usize;
    let tertiary_docs = msg["tertiary_doc_count"].as_u64().unwrap_or(10) as usize;
    let trashed_count = msg["trashed_count"].as_u64().unwrap_or(30) as usize;
    let history_revisions = msg["history_revisions"].as_u64().unwrap_or(15) as usize;
    let large_title = msg["large_title"]
        .as_str()
        .unwrap_or("Large Benchmark Note")
        .to_owned();
    let large_body = msg["large_body"]
        .as_str()
        .unwrap_or("# Large\n\nBody")
        .to_owned();
    let small_body = msg["small_body"]
        .as_str()
        .unwrap_or("# Note\n\nBody")
        .to_owned();

    let backend = cx.update(|cx| workbench.read(cx).perf_backend().clone());

    // 1. Primary workspace with 5 top-level folders
    let ws = backend
        .create_workspace("PerfE2E".to_owned())
        .await
        .map_err(|e| format!("create_workspace: {e}"))?;

    let mut folders = Vec::with_capacity(5);
    for f in 0..5 {
        let fid = create_doc_ready(
            backend.as_ref(),
            ws,
            format!("Folder {f:02}"),
            KIND_FOLDER.to_owned(),
            None,
            cx,
        )
        .await
        .map_err(|e| format!("create folder {f}: {e}"))?;
        folders.push(fid);
    }

    let other = create_doc_ready(
        backend.as_ref(),
        ws,
        "Welcome Note".to_owned(),
        KIND_MARKDOWN.to_owned(),
        Some(folders[0]),
        cx,
    )
    .await
    .map_err(|e| format!("create welcome: {e}"))?;
    set_text_ready(
        backend.as_ref(),
        ws,
        other,
        "# Welcome Note\n\nBaseline note with 暗号化検索テスト and [[Large Benchmark Note]].\n"
            .to_owned(),
        cx,
    )
    .await
    .map_err(|e| format!("set welcome text: {e}"))?;

    for i in 0..doc_count {
        let parent = folders[i % folders.len()];
        let d = create_doc_ready(
            backend.as_ref(),
            ws,
            format!("Note {i:04}"),
            KIND_MARKDOWN.to_owned(),
            Some(parent),
            cx,
        )
        .await
        .map_err(|e| format!("create doc {i}: {e}"))?;
        let link_line = if i % 10 == 0 {
            "\nSee [[Welcome Note]] and 暗号化検索テスト.\n"
        } else {
            "\n"
        };
        set_text_ready(
            backend.as_ref(),
            ws,
            d,
            format!("{small_body}\nIndex {i} quarterly encryption audit.{link_line}"),
            cx,
        )
        .await
        .map_err(|e| format!("set doc {i} text: {e}"))?;
    }

    // Large doc with plugin fenced blocks (mermaid + math), wikilinks, and multi-revision CRDT history
    let large = create_doc_ready(
        backend.as_ref(),
        ws,
        large_title,
        KIND_MARKDOWN.to_owned(),
        Some(folders[0]),
        cx,
    )
    .await
    .map_err(|e| format!("create large doc: {e}"))?;
    let mut current_large = format!(
        "{large_body}\n\n## Diagrams & Equations\n\n```mermaid\ngraph TD\n  A[Client] --> B[Encrypted Engine]\n  B --> C[Phoenix Sync]\n```\n\n```math\nE = mc^2 + \\sum_{{i=1}}^{{n}} x_i\n```\n\nLinks: [[Welcome Note]] · [[Note 0000]]\n"
    );
    set_text_ready(backend.as_ref(), ws, large, current_large.clone(), cx)
        .await
        .map_err(|e| format!("set large text: {e}"))?;
    for rev in 1..history_revisions {
        current_large.push_str(&format!("\n<!-- revision-{rev} -->\n"));
        set_text_ready(backend.as_ref(), ws, large, current_large.clone(), cx)
            .await
            .map_err(|e| format!("set large rev {rev}: {e}"))?;
    }
    let large_len = current_large.len();

    // Seed real comments on large_doc so RightView::Comments is non-empty
    for c in 0..5 {
        let _ = backend
            .post_comment(
                ws,
                large,
                None,
                Some(0..20),
                format!("Benchmark review comment thread #{c}"),
            )
            .await;
    }

    // Seed real trashed documents so Workspace Dialog -> Trash is non-empty
    for t in 0..trashed_count {
        let td = create_doc_ready(
            backend.as_ref(),
            ws,
            format!("Trashed Note {t:03}"),
            KIND_MARKDOWN.to_owned(),
            Some(folders[t % folders.len()]),
            cx,
        )
        .await
        .map_err(|e| format!("create trashed {t}: {e}"))?;
        let _ = set_text_ready(
            backend.as_ref(),
            ws,
            td,
            format!("# Trashed {t}\n\nDeleted content.\n"),
            cx,
        )
        .await;
        backend
            .trash(ws, td)
            .await
            .map_err(|e| format!("trash doc {t}: {e}"))?;
    }

    // 2. Secondary workspace (ws_b) with 2 folders + secondary_docs
    let ws_b = backend
        .create_workspace("PerfE2E-B".to_owned())
        .await
        .map_err(|e| format!("create_workspace B: {e}"))?;
    let folder_b = create_doc_ready(
        backend.as_ref(),
        ws_b,
        "Archive".to_owned(),
        KIND_FOLDER.to_owned(),
        None,
        cx,
    )
    .await
    .map_err(|e| format!("create folder B: {e}"))?;
    for i in 0..secondary_docs {
        let d = create_doc_ready(
            backend.as_ref(),
            ws_b,
            format!("Archive {i:04}"),
            KIND_MARKDOWN.to_owned(),
            Some(folder_b),
            cx,
        )
        .await
        .map_err(|e| format!("create doc B {i}: {e}"))?;
        set_text_ready(
            backend.as_ref(),
            ws_b,
            d,
            format!("# Archive {i}\n\nSecondary workspace note.\n"),
            cx,
        )
        .await
        .map_err(|e| format!("set doc B {i}: {e}"))?;
    }

    // 3. Tertiary workspace (ws_c) so workspace_count >= 3
    let ws_c = backend
        .create_workspace("PerfE2E-C".to_owned())
        .await
        .map_err(|e| format!("create_workspace C: {e}"))?;
    let folder_c = create_doc_ready(
        backend.as_ref(),
        ws_c,
        "Scratch".to_owned(),
        KIND_FOLDER.to_owned(),
        None,
        cx,
    )
    .await
    .map_err(|e| format!("create folder C: {e}"))?;
    for i in 0..tertiary_docs {
        let d = create_doc_ready(
            backend.as_ref(),
            ws_c,
            format!("Scratch {i:03}"),
            KIND_MARKDOWN.to_owned(),
            Some(folder_c),
            cx,
        )
        .await
        .map_err(|e| format!("create doc C {i}: {e}"))?;
        set_text_ready(
            backend.as_ref(),
            ws_c,
            d,
            format!("# Scratch {i}\n\nTertiary note.\n"),
            cx,
        )
        .await
        .map_err(|e| format!("set doc C {i}: {e}"))?;
    }

    // Wait for FTS5 indexing to catch up completely (unindexed == 0 and real search hits).
    // Always call `backend.search(...)` BEFORE reading `backend.unindexed_documents()`
    // because WebBackend updates `unindexed_documents()` from the `Call::Search` reply.
    let index_deadline = now_ms() + 30_000.0;
    let mut fts_caught_up = false;
    while now_ms() < index_deadline {
        if let Ok(hits) = backend.search("encryption audit".to_owned()).await
            && backend.unindexed_documents() == 0
            && !hits.is_empty()
        {
            fts_caught_up = true;
            break;
        }
        sleep_ms(50, cx).await;
    }
    if !fts_caught_up {
        return Err(format!(
            "seed_workspace timed out waiting for FTS5 indexing (unindexed={})",
            backend.unindexed_documents()
        ));
    }

    let features_reply = any_handle
        .update(cx, |_, window, cx| {
            workbench.update(cx, |wb, cx| {
                let r = wb.perf_enable_features_for_seed(cx);
                wb.refresh_lists(cx);
                wb.select_workspace(ws, cx);
                wb.set_open_mode(OpenMode::Rendered, cx);
                wb.perf_close_all_tabs(window, cx);
                r
            })
        })
        .map_err(|e| format!("enable features update: {e}"))?;
    features_reply
        .await
        .map_err(|e| format!("persist features setting: {e}"))?;

    let expected_docs = doc_count + folders.len() + 2;
    let expected_docs_b = secondary_docs + 1;
    wait_for_workspace_loaded(workbench, ws, expected_docs, cx).await?;

    // Expand ALL folders and assert the tree genuinely painted all rows!
    let _ = any_handle.update(cx, |_, _, cx| {
        workbench.update(cx, |wb, cx| {
            let _ = wb.perf_expand_all_folders(cx);
        });
    });

    let _ = any_handle.update(cx, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.open_document(large, window, cx);
        });
    });
    wait_for_doc_ready(workbench, large, large_len, cx).await?;

    // Pin large_doc as bookmark so LeftView::Bookmarks is non-empty!
    let _ = any_handle.update(cx, |_, window, cx| {
        workbench.update(cx, |wb, cx| wb.toggle_bookmark_current(window, cx));
    });

    let _ = settle_ui(any_handle, cx, 20_000).await?;
    let (expanded_rows, painted_rows) =
        verify_tree_painted(any_handle, workbench, expected_docs, cx).await?;

    let (r1, r2) = cx.update(|cx| workbench.update(cx, |wb, _| wb.perf_save_layout_replies()));
    r1.await.map_err(|e| format!("save ui.layout: {e}"))?;
    r2.await
        .map_err(|e| format!("save workspace_layouts: {e}"))?;
    next_frame(any_handle, cx).await;

    Ok(json!({
        "workspace": ws.encode(),
        "workspace_b": ws_b.encode(),
        "workspace_c": ws_c.encode(),
        "folder": folders[0].encode(),
        "large_doc": large.encode(),
        "other_doc": other.encode(),
        "doc_count": expected_docs,
        "doc_count_b": expected_docs_b,
        "trashed_count": trashed_count,
        "history_revisions": history_revisions,
        "large_bytes": large_len,
        "expanded_tree_rows": expanded_rows,
        "painted_tree_rows": painted_rows,
    }))
}

pub(super) async fn wait_for_workspace_loaded<B: Hooks>(
    workbench: &Entity<Workbench<B>>,
    ws: ItemId,
    min_docs: usize,
    cx: &mut AsyncApp,
) -> Result<(), String> {
    wait_until(30_000, cx, |cx| {
        cx.update(|cx| {
            let wb = workbench.read(cx);
            wb.selected_workspace() == Some(ws)
                && wb.perf_documents_loaded()
                && wb.documents().len() >= min_docs
        })
    })
    .await
}

pub(super) async fn wait_for_doc_ready<B: Hooks>(
    workbench: &Entity<Workbench<B>>,
    doc: ItemId,
    min_bytes: usize,
    cx: &mut AsyncApp,
) -> Result<(), String> {
    wait_until(30_000, cx, |cx| {
        cx.update(|cx| {
            let wb = workbench.read(cx);
            let ed_ok = wb.editor().is_some_and(|e| {
                let e = e.read(cx);
                e.resource() == doc && !e.is_pending() && e.synced_text_len() >= min_bytes
            });
            let ren_ok = wb
                .active_tab()
                .and_then(|t| t.rendered.as_ref())
                .is_some_and(|r| r.read(cx).text().len() >= min_bytes);
            ed_ok && ren_ok
        })
    })
    .await
}
