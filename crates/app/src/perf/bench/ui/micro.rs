use std::collections::BTreeSet;
use std::hint::black_box;

use gpui_kit::TestAppContext;

use crate::perf::bench::{emit_metric, is_full_mode, large_markdown_doc, time};
use crate::shared::features::unlinked_mentions;
use crate::shared::graph::{GraphNodeItem, compute_layout};
use crate::shared::model::{DocumentItem, ItemId};
use crate::shared::rendered::find::find_all_matches;
use crate::shared::rendered_markdown::render_inline_styled;
use crate::shared::sidebar_tree::{TreeRow, shown};

fn id(n: u64) -> ItemId {
    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&n.to_le_bytes());
    ItemId(bytes)
}

#[test]
#[ignore = "perf measurement"]
fn ui_markdown_navigation_and_rpc_microbenches() {
    let full = is_full_mode();
    let doc_100k = large_markdown_doc(100 * 1024);

    // 1. Find in document: ASCII and Japanese/Unicode case-insensitive on 100 KiB doc
    for _ in 0..3 {
        black_box(find_all_matches(&doc_100k, "synchronization", false));
        black_box(find_all_matches(&doc_100k, "暗号化", false));
    }
    let mut ascii_find = Vec::with_capacity(40);
    let mut cjk_find = Vec::with_capacity(40);
    for _ in 0..40 {
        ascii_find.push(
            time(|| {
                let m = black_box(find_all_matches(
                    black_box(&doc_100k),
                    black_box("synchronization"),
                    false,
                ));
                assert!(!m.is_empty());
            })
            .1,
        );
        cjk_find.push(
            time(|| {
                let m = black_box(find_all_matches(
                    black_box(&doc_100k),
                    black_box("暗号化"),
                    false,
                ));
                assert!(!m.is_empty());
            })
            .1,
        );
    }
    emit_metric(
        "ui",
        "ui.find_matches_ascii_100kib",
        "rendered::find::find_all_matches(ASCII, 100 KiB)",
        ascii_find,
        None,
        serde_json::json!({"bytes": doc_100k.len()}),
    );
    emit_metric(
        "ui",
        "ui.find_matches_unicode_100kib",
        "rendered::find::find_all_matches(CJK/Unicode, 100 KiB)",
        cjk_find,
        None,
        serde_json::json!({"bytes": doc_100k.len()}),
    );

    // 2. GraphView force-directed layout (500 / 2,000 nodes)
    let graph_n = if full { 2_000 } else { 500 };
    let graph_nodes: Vec<GraphNodeItem> = (0..graph_n)
        .map(|i| GraphNodeItem {
            resource: id(50_000 + i as u64),
            title: format!("Graph Note {i:04}"),
            tags: vec![format!("tag-{}", i % 10)],
        })
        .collect();
    let graph_edges: Vec<(usize, usize)> = (0..graph_n)
        .flat_map(|i| [(i, (i + 1) % graph_n), (i, (i * 7 + 3) % graph_n)])
        .collect();
    black_box(compute_layout(&graph_nodes, &graph_edges));
    let mut graph_samples = Vec::with_capacity(10);
    for _ in 0..10 {
        graph_samples.push(
            time(|| {
                let coords = black_box(compute_layout(
                    black_box(&graph_nodes),
                    black_box(&graph_edges),
                ));
                assert_eq!(coords.len(), graph_n);
            })
            .1,
        );
    }
    emit_metric(
        "ui",
        "ui.graph_compute_layout",
        "graph::compute_layout (Fruchterman-Reingold)",
        graph_samples,
        None,
        serde_json::json!({"nodes": graph_n, "edges": graph_edges.len()}),
    );

    // 5. sidebar_tree::shown on 2,000 / 5,000 nested rows
    let row_count: usize = if full { 5_000 } else { 2_000 };
    let mut rows = Vec::with_capacity(row_count);
    let mut open = BTreeSet::new();
    let mut folders = Vec::new();
    for i in 0..100u64 {
        let fid = id(i + 1);
        let parent = (i >= 20).then(|| folders[(i as usize) % 20]);
        folders.push(fid);
        open.insert(fid);
        rows.push(TreeRow {
            id: fid,
            parent,
            title: format!("Folder {i}").into(),
            folder: true,
            selected: false,
            theme: None,
            detail: None,
            icon: None,
            color: None,
        });
    }
    for i in 0..(row_count - folders.len()) {
        let parent = folders[i % folders.len()];
        rows.push(TreeRow {
            id: id(1000 + i as u64),
            parent: Some(parent),
            title: format!("Document {i:04}").into(),
            folder: false,
            selected: i == 0,
            theme: None,
            detail: None,
            icon: None,
            color: None,
        });
    }
    for _ in 0..3 {
        black_box(shown(&rows, &open));
    }
    let mut samples = Vec::with_capacity(30);
    for _ in 0..30 {
        samples.push(
            time(|| {
                let vis = black_box(shown(black_box(&rows), black_box(&open)));
                assert_eq!(vis.len(), row_count);
            })
            .1,
        );
    }
    emit_metric(
        "ui",
        "ui.sidebar_tree_shown",
        "sidebar_tree::shown() visibility + depth scan",
        samples,
        None,
        serde_json::json!({"rows": row_count}),
    );

    // 6. unlinked_mentions on 100 KiB text x 1,000 / 2,000 docs (with real matches!)
    let ws = id(999_999);
    let cur = id(999_998);
    let docs_count = if full { 2_000 } else { 1_000 };
    let docs: Vec<DocumentItem> = (0..docs_count)
        .map(|i| DocumentItem {
            resource: id(20_000 + i as u64),
            title: format!("Note {i:04} Project"),
            kind: refmd_model::KIND_MARKDOWN.into(),
            parent: None,
            trashed: None,
        })
        .collect();
    for _ in 0..2 {
        black_box(unlinked_mentions(&doc_100k, ws, cur, &docs));
    }
    let mut samples = Vec::with_capacity(15);
    for _ in 0..15 {
        samples.push(
            time(|| {
                let found = black_box(unlinked_mentions(
                    black_box(&doc_100k),
                    ws,
                    cur,
                    black_box(&docs),
                ));
                assert!(!found.is_empty());
            })
            .1,
        );
    }
    emit_metric(
        "ui",
        "ui.unlinked_mentions_100kib",
        "features::unlinked_mentions(100 KiB x N docs, matching titles)",
        samples,
        None,
        serde_json::json!({"bytes": doc_100k.len(), "docs": docs_count}),
    );
}

#[gpui_kit::test]
#[ignore = "perf measurement"]
fn ui_inline_markdown_unmatched_delims(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let mut nasty_line = String::with_capacity(4096);
    for i in 0..80 {
        nasty_line.push_str(&format!(
            "snake_case_var_{i} * factor_{i} + arr[{i} + price_${i} "
        ));
    }
    let mut samples = Vec::with_capacity(60);
    cx.update(|cx| {
        for _ in 0..5 {
            black_box(render_inline_styled(&nasty_line, cx));
        }
        for _ in 0..60 {
            samples.push(
                time(|| {
                    let rendered = black_box(render_inline_styled(black_box(&nasty_line), cx));
                    assert!(!rendered.text.is_empty());
                })
                .1,
            );
        }
    });
    emit_metric(
        "ui",
        "ui.markdown_inline_unmatched",
        "render_inline_styled() on unmatched-delimiter line",
        samples,
        None,
        serde_json::json!({"line_bytes": nasty_line.len()}),
    );
}
