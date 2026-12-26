use super::*;

/// Comprehensive baseline covering core engine hot paths, scaling curves,
/// SQLite EXPLAIN QUERY PLAN checks, comments, history, 10 MiB attachments,
/// 1 MiB documents, bulk trash/purge, and peak RSS.
#[test]
#[ignore = "a measurement; run with --ignored --release"]
fn engine_hotpaths_baseline() {
    use refmd_engine::plugin_host::{PluginScope, document_id};
    use refmd_engine::presence::Generations;
    use std::collections::BTreeSet;
    use std::hint::black_box;

    let full = is_full_mode();
    let doc_count: usize = if full { 1_000 } else { 250 };
    let directory = tempfile::tempdir().unwrap();
    let mut rng = Rng(0x5eed_cafe_0001_2026);
    let corpus = Corpus::new(&mut rng);
    let mut server = LocalServer::default();
    let alice_db = directory.path().join("alice.db");
    let bob_db = directory.path().join("bob.db");
    let carol_db = directory.path().join("carol.db");
    let (mut alice, _a, alice_key) = person(&mut server, &alice_db);
    let (mut bob, b, _) = person(&mut server, &bob_db);
    let (mut carol, c, _) = person(&mut server, &carol_db);
    learn(&mut alice, &bob);
    learn(&mut alice, &carol);
    learn(&mut bob, &alice);
    learn(&mut carol, &alice);

    let workspace = alice.create_workspace("PerfBase", now()).unwrap();
    server.sync(&mut alice).unwrap();
    let editor = role(&alice, workspace, "Editor");
    let bob_log = alice.account_log(&b).unwrap().clone();
    alice
        .add_member(workspace, &bob_log, editor, now())
        .unwrap();
    server.sync(&mut alice).unwrap();

    // Populate folders + Markdown notes with frontmatter, tags, and backlinks.
    let mut folders = Vec::new();
    for i in 0..10 {
        folders.push(
            alice
                .create_document(workspace, &format!("Folder {i}"), KIND_FOLDER, None, now())
                .unwrap(),
        );
    }
    let hub = alice
        .create_document(
            workspace,
            "Hub Note",
            KIND_MARKDOWN,
            Some(folders[0]),
            now(),
        )
        .unwrap();
    alice
        .set_document_text(
            workspace,
            hub,
            "---\nstatus: active\npriority: 1\n---\n# Hub Note\n\nCentral index #hub #perf.\n",
            now(),
        )
        .unwrap();

    let hub_token = document_id(workspace, hub);
    let (ws_b64, hub_b64) = hub_token.split_once('.').unwrap();
    let hub_link = format!("\nSee [Hub Note](refmd://items/{ws_b64}/{hub_b64}) #linked\n");

    let mut docs = Vec::with_capacity(doc_count);
    for i in 0..doc_count {
        let parent = folders[i % folders.len()];
        let title = format!("Note {i:04} {}", corpus.word(&mut rng));
        let doc = alice
            .create_document(workspace, &title, KIND_MARKDOWN, Some(parent), now())
            .unwrap();
        let body = format!(
            "---\nstatus: {}\nscore: {}\ntags:\n  - topic-{}\n---\n{}",
            if i % 2 == 0 { "done" } else { "todo" },
            i % 10,
            i % 15,
            corpus.document(&mut rng, i, 1200)
        ) + if i % 5 == 0 { &hub_link } else { "\n" };
        alice
            .set_document_text(workspace, doc, &body, now())
            .unwrap();
        docs.push(doc);
        if (i + 1) % 50 == 0 {
            server.sync(&mut alice).unwrap();
        }
    }
    server.sync(&mut alice).unwrap();

    // Create a 100 KiB document with 400 edits of history.
    let big = alice
        .create_document(workspace, "Large 100KiB", KIND_MARKDOWN, None, now())
        .unwrap();
    grow_document(
        &mut alice,
        workspace,
        big,
        &corpus,
        &mut rng,
        100 * 1024,
        400,
    );
    server.sync(&mut alice).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();

    // ---- SQLite EXPLAIN QUERY PLAN checks (structural scan, temp-sort & bound-column audit) ----
    {
        let conn = alice.store().connection();
        let audited_queries: &[(&str, &str, &[&str])] = &[
            (
                "objects_scope_type_all",
                "SELECT position, object, status FROM objects WHERE scope_kind = 1 AND scope_id = X'00' AND object_type = 32 ORDER BY position, part",
                &[
                    "objects_by_scope_type_pos_all",
                    "scope_kind=",
                    "scope_id=",
                    "object_type=",
                ],
            ),
            (
                "objects_scope_type_status_ordered",
                "SELECT object FROM objects WHERE scope_kind = 1 AND scope_id = X'00' AND object_type = 34 AND status = 1 ORDER BY position, part",
                &[
                    "objects_by_scope_type_pos",
                    "scope_kind=",
                    "scope_id=",
                    "object_type=",
                    "status=",
                ],
            ),
            (
                "objects_scope_multi_type_manifests",
                "SELECT position, part, object FROM objects WHERE scope_kind = 1 AND scope_id = X'00' AND object_type IN (17, 42) AND status = 1",
                &[
                    "objects_by_scope_type_pos",
                    "scope_kind=",
                    "scope_id=",
                    "object_type=",
                    "status=",
                ],
            ),
            (
                "objects_scope_multi_type_deliveries",
                "SELECT position, part, object FROM objects WHERE scope_kind = 1 AND scope_id = X'00' AND object_type IN (11, 31) AND status = 1",
                &[
                    "objects_by_scope_type_pos",
                    "scope_kind=",
                    "scope_id=",
                    "object_type=",
                    "status=",
                ],
            ),
            (
                "objects_account_enrollment",
                "SELECT position, stored_at, object FROM objects WHERE scope_kind = 0 AND scope_id = X'00' AND object_type IN (2, 3, 4, 5, 6, 7, 8, 9)",
                &[
                    "objects_by_scope_type_pos_all",
                    "scope_kind=",
                    "scope_id=",
                    "object_type=",
                ],
            ),
            (
                "objects_account_preferences",
                "SELECT object FROM objects WHERE scope_kind = 0 AND scope_id = X'00' AND object_type = 6 ORDER BY position",
                &[
                    "objects_by_scope_type_pos_all",
                    "scope_kind=",
                    "scope_id=",
                    "object_type=",
                ],
            ),
            (
                "objects_kind_type_status_names",
                "SELECT scope_id, object FROM objects WHERE scope_kind = 1 AND object_type = 30 AND status = 1 ORDER BY position",
                &[
                    "objects_by_kind_type_pos",
                    "scope_kind=",
                    "object_type=",
                    "status=",
                ],
            ),
            (
                "objects_kind_multi_type_notifications",
                "SELECT scope_id, stored_at, object FROM objects WHERE scope_kind = 1 AND object_type IN (18, 46) AND status = 1",
                &[
                    "objects_by_kind_type_pos",
                    "scope_kind=",
                    "object_type=",
                    "status=",
                ],
            ),
            (
                "objects_resource_single_type_comment_post",
                "SELECT object FROM objects WHERE scope_kind = 1 AND scope_id = X'00' AND resource = X'01' AND object_type = 44 AND status = 1 ORDER BY position",
                &[
                    "objects_by_resource_type_pos",
                    "scope_kind=",
                    "scope_id=",
                    "resource=",
                    "object_type=",
                    "status=",
                ],
            ),
            (
                "objects_resource_multi_type_comments",
                "SELECT position, part, object FROM objects WHERE scope_kind = 1 AND scope_id = X'00' AND resource = X'01' AND object_type IN (16, 44) AND status = 1",
                &[
                    "objects_by_resource_type_pos",
                    "scope_kind=",
                    "scope_id=",
                    "resource=",
                    "object_type=",
                    "status=",
                ],
            ),
            (
                "objects_resource_guest_content",
                "SELECT position, part, object FROM objects WHERE scope_kind = 1 AND scope_id = X'00' AND resource = X'01' AND object_type IN (14, 15, 40, 41) AND status = 1",
                &[
                    "objects_by_resource_type_pos",
                    "scope_kind=",
                    "scope_id=",
                    "resource=",
                    "object_type=",
                    "status=",
                ],
            ),
            (
                "objects_resource_updates_since_snapshot",
                "SELECT count(*), coalesce(sum(length(object)), 0) FROM objects INDEXED BY objects_by_resource_type_pos WHERE scope_id = X'00' AND resource = X'01' AND scope_kind = 1 AND object_type IN (14, 40) AND status = 1 AND position > coalesce((SELECT max(position) FROM objects INDEXED BY objects_by_resource_type_pos WHERE scope_id = X'00' AND resource = X'01' AND scope_kind = 1 AND object_type IN (15, 41) AND status = 1), 0)",
                &[
                    "objects_by_resource_type_pos",
                    "scope_kind=",
                    "scope_id=",
                    "resource=",
                    "object_type=",
                    "status=",
                ],
            ),
            (
                "objects_resource_all_pos",
                "SELECT position, object FROM objects WHERE scope_kind = 1 AND scope_id = X'00' AND resource = X'01' ORDER BY position, part",
                &[
                    "objects_by_resource_pos",
                    "scope_kind=",
                    "scope_id=",
                    "resource=",
                ],
            ),
            (
                "objects_pending_retry",
                "SELECT position, object FROM objects INDEXED BY objects_pending WHERE scope_kind = 1 AND scope_id = X'00' AND status = 0 ORDER BY position",
                &["objects_pending", "scope_kind=", "scope_id="],
            ),
            (
                "objects_unread_recovery",
                "SELECT position, object FROM objects INDEXED BY objects_unread WHERE scope_id = X'00' AND unread = 1 AND scope_kind = 1 ORDER BY position",
                &["objects_unread", "scope_id="],
            ),
            (
                "objects_loose_workspace_discovery_cte",
                "WITH RECURSIVE ws(id) AS (SELECT (SELECT scope_id FROM objects WHERE scope_kind = 1 ORDER BY scope_id LIMIT 1) UNION ALL SELECT (SELECT scope_id FROM objects WHERE scope_kind = 1 AND scope_id > ws.id ORDER BY scope_id LIMIT 1) FROM ws WHERE ws.id IS NOT NULL) SELECT id FROM ws WHERE id IS NOT NULL",
                &["scope_kind=", "scope_id>"],
            ),
            (
                "objects_checkpoint_delta_stream",
                "SELECT object FROM objects WHERE scope_kind = 1 AND scope_id = X'00' AND status = 1 AND position > 100 ORDER BY position, part",
                &["scope_kind=", "scope_id=", "position>"],
            ),
            (
                "objects_ingest_known_probe",
                "SELECT 1 FROM objects WHERE scope_kind = 1 AND scope_id = X'00' AND position = 42",
                &["scope_kind=", "scope_id=", "position="],
            ),
            (
                "documents_plugin_data_lookup",
                "SELECT resource FROM documents WHERE workspace = X'00' AND kind = 'plugin-data' AND title = 'org.refmd.bases' ORDER BY resource LIMIT 1",
                &["documents_by_kind_title", "workspace=", "kind=", "title="],
            ),
            (
                "documents_pk_lookup",
                "SELECT search_rowid FROM documents WHERE workspace = X'00' AND resource = X'01'",
                &["workspace=", "resource="],
            ),
            (
                "opened_notifications_cutoff",
                "SELECT stored_at FROM opened_notifications WHERE workspace = X'00' ORDER BY stored_at DESC LIMIT 1 OFFSET 99",
                &["opened_notifications_by_ws_stored", "workspace="],
            ),
            (
                "opened_notifications_prune_range",
                "SELECT hash FROM opened_notifications WHERE workspace = X'00' AND stored_at < 1000",
                &[
                    "opened_notifications_by_ws_stored",
                    "workspace=",
                    "stored_at<",
                ],
            ),
            (
                "attachment_chunks_pending_workspace",
                "SELECT 1 FROM attachment_chunks WHERE workspace = X'00' AND uploaded = 0 LIMIT 1",
                &["attachment_chunks_pending", "workspace="],
            ),
            (
                "attachment_chunks_pending_remaining",
                "SELECT count(*) FROM attachment_chunks WHERE workspace = X'00' AND attachment = X'01' AND uploaded = 0",
                &["attachment_chunks_pending", "workspace=", "attachment="],
            ),
            (
                "attachment_chunks_pk_load",
                "SELECT ciphertext FROM attachment_chunks WHERE workspace = X'00' AND attachment = X'01' AND chunk = 0",
                &["workspace=", "attachment=", "chunk="],
            ),
            (
                "outbox_by_scope_ordered",
                "SELECT id, submission, intent FROM outbox WHERE scope_kind = 1 AND scope_id = X'00' ORDER BY id",
                &["outbox_by_scope", "scope_kind=", "scope_id="],
            ),
            (
                "outbox_control_by_scope_ordered",
                "SELECT id, submission, intent FROM outbox WHERE scope_kind = 1 AND scope_id = X'00' AND is_control = 1 ORDER BY id",
                &["outbox_control_by_scope", "scope_kind=", "scope_id="],
            ),
        ];

        let mut bad_plans: Vec<String> = Vec::new();
        let mut plan_map = serde_json::Map::new();
        for (label, sql, required) in audited_queries {
            let (is_bad, plan) = sqlite_plan_has_scan(conn, sql, required);
            if is_bad {
                bad_plans.push(format!("{label}: {plan}"));
            }
            plan_map.insert((*label).to_owned(), serde_json::Value::String(plan));
        }
        assert!(
            bad_plans.is_empty(),
            "unindexed SQLite scan, temp B-tree sort, or unbound filter column detected:\n{}",
            bad_plans.join("\n")
        );
        emit_scalar(
            "engine.sqlite_plan_scans",
            "Count of unindexed SQLite scans / temp sorts across 27 hot query shapes (0 = ideal)",
            "count",
            bad_plans.len() as f64,
            Some(0.0),
            serde_json::json!({
                "audited_queries": audited_queries.len(),
                "full_table_scan": !bad_plans.is_empty(),
                "plans": plan_map,
            }),
        );
    }

    // 1. permissions() hot path (warmup + black_box)
    for _ in 0..5 {
        black_box(alice.permissions(workspace));
    }
    let mut samples = Vec::with_capacity(100);
    for _ in 0..100 {
        samples.push(
            time(|| {
                let p = black_box(alice.permissions(black_box(workspace)));
                assert!(p.is_some());
            })
            .1,
        );
    }
    emit_metric(
        "engine.permissions",
        "Engine::permissions(workspace)",
        samples,
        None,
        serde_json::json!({"docs": doc_count}),
    );

    // 2. workspaces() listing
    for _ in 0..3 {
        black_box(alice.workspaces().unwrap());
    }
    let mut samples = Vec::with_capacity(40);
    for _ in 0..40 {
        samples.push(
            time(|| {
                let ws = black_box(alice.workspaces().unwrap());
                assert!(!ws.is_empty());
            })
            .1,
        );
    }
    emit_metric(
        "engine.workspaces_list",
        "Engine::workspaces()",
        samples,
        None,
        serde_json::json!({"docs": doc_count}),
    );

    // 3. documents() tree listing
    for _ in 0..3 {
        black_box(alice.documents(workspace).unwrap());
    }
    let mut samples = Vec::with_capacity(25);
    for _ in 0..25 {
        samples.push(
            time(|| {
                let list = black_box(alice.documents(black_box(workspace)).unwrap());
                assert!(list.len() >= doc_count);
            })
            .1,
        );
    }
    emit_metric(
        "engine.documents_list",
        "Engine::documents(workspace)",
        samples,
        None,
        serde_json::json!({"docs": doc_count}),
    );

    // 4. search() (note: 200ms SLA target is enforced on 10k docs in search_ten_thousand_documents)
    let _ = alice.index_documents().unwrap();
    for _ in 0..3 {
        black_box(alice.search("encryption audit").unwrap());
    }
    let mut samples = Vec::with_capacity(25);
    for _ in 0..25 {
        samples.push(
            time(|| {
                let hits = black_box(alice.search(black_box("encryption audit")).unwrap());
                assert!(!hits.is_empty());
            })
            .1,
        );
    }
    emit_metric(
        "engine.search_phrase",
        "Engine::search(\"encryption audit\")",
        samples,
        None,
        serde_json::json!({"docs": doc_count}),
    );

    // 5. backlinks() & workspace_tags()
    for _ in 0..3 {
        black_box(alice.backlinks(workspace, hub).unwrap());
        black_box(alice.workspace_tags(workspace).unwrap());
    }
    let mut backlink_samples = Vec::with_capacity(25);
    let mut tags_samples = Vec::with_capacity(25);
    for _ in 0..25 {
        backlink_samples.push(
            time(|| {
                let bl = black_box(alice.backlinks(workspace, hub).unwrap());
                assert!(!bl.is_empty());
            })
            .1,
        );
        tags_samples.push(
            time(|| {
                let tags = black_box(alice.workspace_tags(workspace).unwrap());
                assert!(!tags.is_empty());
            })
            .1,
        );
    }
    emit_metric(
        "engine.backlinks",
        "Engine::backlinks(hub)",
        backlink_samples,
        None,
        serde_json::json!({"docs": doc_count}),
    );
    emit_metric(
        "engine.workspace_tags",
        "Engine::workspace_tags(workspace)",
        tags_samples,
        None,
        serde_json::json!({"docs": doc_count}),
    );

    // 6. document_text() on cached 100 KiB doc (400 edits)
    let big_len = alice.document_text(workspace, big).unwrap().len();
    for _ in 0..3 {
        black_box(alice.document_text(workspace, big).unwrap());
    }
    let mut samples = Vec::with_capacity(25);
    for _ in 0..25 {
        samples.push(
            time(|| {
                let text = black_box(alice.document_text(workspace, big).unwrap());
                assert_eq!(text.len(), big_len);
            })
            .1,
        );
    }
    emit_metric(
        "engine.document_text_100kib",
        "Engine::document_text(100 KiB, 400 edits)",
        samples,
        Some(500.0),
        serde_json::json!({"bytes": big_len}),
    );

    // 7. edit_document() single char on 100 KiB doc (flush between edits so outbox stays depth 0)
    let mut samples = Vec::with_capacity(25);
    for i in 0..25 {
        let (_, took) = time(|| {
            alice
                .edit_document(workspace, big, now(), |document| {
                    document
                        .body()
                        .insert((i * 11) % 5000, "x")
                        .map_err(|_| refmd_engine::Error::Internal("insert"))
                })
                .unwrap();
        });
        samples.push(took);
        server.sync(&mut alice).unwrap();
    }
    server.sync(&mut bob).unwrap();
    emit_metric(
        "engine.edit_document_100kib",
        "Engine::edit_document(1 char, 100 KiB, empty outbox)",
        samples,
        None,
        serde_json::json!({"bytes": big_len}),
    );

    // 8. presence seal & open (warmup + 40 samples on 100 KiB doc)
    let mut gens = Generations::default();
    for _ in 0..3 {
        let p = alice
            .seal_presence_with_name(workspace, big, (10, 10), now(), Some("Alice"), &mut gens)
            .unwrap();
        let _ = bob.open_presence(workspace, big, &p).unwrap();
    }
    let mut seal_samples = Vec::with_capacity(40);
    let mut open_samples = Vec::with_capacity(40);
    for i in 0..40 {
        let pos = (i * 97) % 10_000;
        let (packet, took) = time(|| {
            black_box(
                alice
                    .seal_presence_with_name(
                        workspace,
                        big,
                        (pos, pos),
                        now(),
                        Some("Alice"),
                        &mut gens,
                    )
                    .unwrap(),
            )
        });
        seal_samples.push(took);
        let (_, took) = time(|| {
            let peer = black_box(bob.open_presence(workspace, big, &packet).unwrap());
            assert_eq!(peer.head, pos);
        });
        open_samples.push(took);
    }
    emit_metric(
        "engine.presence_seal_100kib",
        "Engine::seal_presence_with_name(100 KiB)",
        seal_samples,
        None,
        serde_json::json!({"bytes": big_len}),
    );
    emit_metric(
        "engine.presence_open_100kib",
        "Engine::open_presence(100 KiB)",
        open_samples,
        None,
        serde_json::json!({"bytes": big_len}),
    );

    // 9. Outbox depth scaling: fixed depth=0 vs depth=100 on one actively edited doc
    let outbox_doc = docs[0];
    let mut depth0 = Vec::with_capacity(20);
    for i in 0..20 {
        let (_, took) = time(|| {
            alice
                .edit_document(workspace, outbox_doc, now(), |d| {
                    d.body()
                        .insert(i % 20, "q")
                        .map_err(|_| refmd_engine::Error::Internal("insert"))
                })
                .unwrap();
        });
        depth0.push(took);
        server.sync(&mut alice).unwrap();
    }
    // Pre-fill outbox with 100 queued edits without flushing.
    for i in 0..100 {
        alice
            .edit_document(workspace, docs[(i % 10) + 1], now(), |d| {
                d.body()
                    .insert(0, "p")
                    .map_err(|_| refmd_engine::Error::Internal("insert"))
            })
            .unwrap();
    }
    let mut depth100 = Vec::with_capacity(20);
    for i in 0..20 {
        depth100.push(
            time(|| {
                alice
                    .edit_document(workspace, outbox_doc, now(), |d| {
                        d.body()
                            .insert(i % 20, "r")
                            .map_err(|_| refmd_engine::Error::Internal("insert"))
                    })
                    .unwrap();
            })
            .1,
        );
    }
    let p50_d0 = emit_metric(
        "engine.edit_outbox_depth_0",
        "Single-doc edit with empty outbox",
        depth0,
        None,
        serde_json::json!({"queued": 0}),
    );
    let p50_d100 = emit_metric(
        "engine.edit_outbox_depth_100",
        "Single-doc edit with 100 queued outbox items",
        depth100,
        None,
        serde_json::json!({"queued": 100}),
    );
    emit_scalar(
        "engine.outbox_depth_scaling",
        "Outbox depth 100 / depth 0 latency ratio (1.0x = O(1))",
        "ratio",
        if p50_d0 > 0.0 { p50_d100 / p50_d0 } else { 1.0 },
        None,
        serde_json::json!({"scaling_ratio": ((p50_d100 / p50_d0.max(0.001)) * 100.0).round() / 100.0}),
    );
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();

    // 10. Remote edit take-in on 100 KiB doc (warmup + 30 samples)
    for _ in 0..3 {
        alice
            .edit_document(workspace, big, now(), |d| {
                d.body()
                    .insert(0, "w")
                    .map_err(|_| refmd_engine::Error::Internal("insert"))
            })
            .unwrap();
        server
            .flush(&mut alice, Scope::Workspace(workspace))
            .unwrap();
        server
            .catch_up(&mut bob, Scope::Workspace(workspace))
            .unwrap();
    }
    let mut remote_samples = Vec::with_capacity(30);
    for i in 0..30 {
        alice
            .edit_document(workspace, big, now(), |document| {
                document
                    .body()
                    .insert((i * 19) % 5000, "z")
                    .map_err(|_| refmd_engine::Error::Internal("insert"))
            })
            .unwrap();
        server
            .flush(&mut alice, Scope::Workspace(workspace))
            .unwrap();
        remote_samples.push(
            time(|| {
                server
                    .catch_up(&mut bob, Scope::Workspace(workspace))
                    .unwrap();
            })
            .1,
        );
    }
    emit_metric(
        "engine.remote_edit_take_in_100kib",
        "Bob catch_up 1 remote edit (100 KiB)",
        remote_samples,
        None,
        serde_json::json!({"bytes": big_len}),
    );
    server.sync(&mut alice).unwrap();

    // 11. Comments: 50 comments on 100 KiB doc (exposes ML-DSA-87 re-verify on list)
    for i in 0..50 {
        let start = (i * 100) % 4000;
        alice
            .post_comment(
                workspace,
                big,
                None,
                Some(start..(start + 20)),
                &format!("Review comment #{i} on encryption section."),
                now(),
            )
            .unwrap();
    }
    server.sync(&mut alice).unwrap();
    for _ in 0..2 {
        black_box(alice.comments(workspace, big).unwrap());
    }
    let mut comment_samples = Vec::with_capacity(15);
    for _ in 0..15 {
        comment_samples.push(
            time(|| {
                let threads = black_box(alice.comments(workspace, big).unwrap());
                assert_eq!(threads.len(), 50);
            })
            .1,
        );
    }
    emit_metric(
        "engine.comments_list_50",
        "Engine::comments() decrypting 50 threads on 100 KiB doc",
        comment_samples,
        None,
        serde_json::json!({"threads": 50}),
    );

    // 12. History: document_versions + document_text_at on 400-edit 100 KiB doc
    for _ in 0..2 {
        black_box(alice.document_versions(workspace, big).unwrap());
    }
    let mut ver_samples = Vec::with_capacity(15);
    let mut versions_cache = Vec::new();
    for _ in 0..15 {
        let (vers, took) = time(|| black_box(alice.document_versions(workspace, big).unwrap()));
        ver_samples.push(took);
        versions_cache = vers;
    }
    emit_metric(
        "engine.history_versions_400",
        "Engine::document_versions() on 400-edit 100 KiB doc",
        ver_samples,
        None,
        serde_json::json!({"versions": versions_cache.len()}),
    );
    if let Some(mid) = versions_cache.get(versions_cache.len() / 2) {
        let mut at_samples = Vec::with_capacity(15);
        for _ in 0..15 {
            at_samples.push(
                time(|| {
                    let text = black_box(alice.document_text_at(workspace, big, mid).unwrap());
                    assert!(text.is_some());
                })
                .1,
            );
        }
        emit_metric(
            "engine.history_text_at_mid",
            "Engine::document_text_at() midpoint of 400-edit doc",
            at_samples,
            None,
            serde_json::json!({"versions": versions_cache.len()}),
        );
    }

    // 13. Attachment: 10 MiB encrypt/store + attachment_status check
    let att_bytes: Vec<u8> = (0..(10 * 1024 * 1024))
        .map(|i| ((i * 31 + 7) & 0xFF) as u8)
        .collect();
    let ((att_id, _), add_took) = time(|| {
        alice
            .add_named_attachment(workspace, big, "blob-10m.bin", &att_bytes, now())
            .unwrap()
    });
    server.sync(&mut alice).unwrap();
    emit_metric(
        "engine.attachment_10mib_add",
        "Engine::add_named_attachment(10 MiB, 10 chunks)",
        vec![add_took],
        None,
        serde_json::json!({"bytes": att_bytes.len()}),
    );
    for _ in 0..2 {
        black_box(alice.attachment_status(workspace, att_id).unwrap());
    }
    let mut status_samples = Vec::with_capacity(15);
    for _ in 0..15 {
        status_samples.push(
            time(|| {
                let st = black_box(alice.attachment_status(workspace, att_id).unwrap());
                assert!(st.is_some());
            })
            .1,
        );
    }
    emit_metric(
        "engine.attachment_10mib_status",
        "Engine::attachment_status(10 MiB, 10 chunks)",
        status_samples,
        None,
        serde_json::json!({"bytes": att_bytes.len()}),
    );

    // 14. 1 MiB document (§2.2 scale limit): set + edit + read
    let doc_1m = alice
        .create_document(workspace, "Max 1MiB Doc", KIND_MARKDOWN, None, now())
        .unwrap();
    let body_1m = corpus.document(&mut rng, 9999, 1024 * 1024);
    alice
        .set_document_text(workspace, doc_1m, &body_1m, now())
        .unwrap();
    server.sync(&mut alice).unwrap();
    // Warmup 3x before measuring 1 MiB read & edit (n=20).
    for _ in 0..3 {
        black_box(alice.document_text(workspace, doc_1m).unwrap());
        alice
            .edit_document(workspace, doc_1m, now(), |d| {
                d.body()
                    .insert(0, "w")
                    .map_err(|_| refmd_engine::Error::Internal("insert"))
            })
            .unwrap();
        server.sync(&mut alice).unwrap();
    }
    let mut read_1m = Vec::with_capacity(20);
    for _ in 0..20 {
        read_1m.push(
            time(|| {
                let t = black_box(alice.document_text(workspace, doc_1m).unwrap());
                assert!(t.len() >= 1024 * 1024);
            })
            .1,
        );
    }
    let mut edit_1m = Vec::with_capacity(20);
    for i in 0..20 {
        let (_, took) = time(|| {
            alice
                .edit_document(workspace, doc_1m, now(), |d| {
                    d.body()
                        .insert(i * 17, "m")
                        .map_err(|_| refmd_engine::Error::Internal("insert"))
                })
                .unwrap();
        });
        edit_1m.push(took);
        server.sync(&mut alice).unwrap();
    }
    emit_metric(
        "engine.document_text_1mib",
        "Engine::document_text(1 MiB doc, req 2.2 scale)",
        read_1m,
        None,
        serde_json::json!({"bytes": body_1m.len()}),
    );
    emit_metric(
        "engine.edit_document_1mib",
        "Engine::edit_document(1 char, 1 MiB doc, req 2.2 scale)",
        edit_1m,
        None,
        serde_json::json!({"bytes": body_1m.len()}),
    );

    // 15. Plugin host calls: fixed-doc document.get & documents.query
    let scope = PluginScope {
        plugin: "org.refmd.bases".into(),
        types: vec!["base".into()],
        workspaces: BTreeSet::from([workspace]),
        reads: true,
        writes: true,
        personal: false,
        context: BTreeSet::new(),
    };
    let fixed_doc_tok = document_id(workspace, docs[0]);
    for _ in 0..3 {
        black_box(
            alice
                .plugin_host_call(
                    &scope,
                    "document.get",
                    &serde_json::json!({ "document": fixed_doc_tok }),
                    now(),
                )
                .unwrap(),
        );
    }
    let mut get_samples = Vec::with_capacity(40);
    for _ in 0..40 {
        get_samples.push(
            time(|| {
                black_box(
                    alice
                        .plugin_host_call(
                            &scope,
                            "document.get",
                            &serde_json::json!({ "document": fixed_doc_tok }),
                            now(),
                        )
                        .unwrap(),
                );
            })
            .1,
        );
    }
    emit_metric(
        "engine.plugin_document_get",
        "plugin_host_call(document.get, fixed doc)",
        get_samples,
        None,
        serde_json::json!({"docs": doc_count}),
    );

    // Warm up once, then 8 samples for plugin_query_frontmatter
    let _ = alice
        .plugin_host_call(
            &scope,
            "documents.query",
            &serde_json::json!({ "fields": ["front_matter", "tags", "created", "modified"] }),
            now(),
        )
        .unwrap();
    let mut query_samples = Vec::with_capacity(8);
    for _ in 0..8 {
        query_samples.push(
            time(|| {
                black_box(
                    alice
                        .plugin_host_call(
                            &scope,
                            "documents.query",
                            &serde_json::json!({
                                "fields": ["front_matter", "tags", "created", "modified"]
                            }),
                            now(),
                        )
                        .unwrap(),
                );
            })
            .1,
        );
    }
    emit_metric(
        "engine.plugin_query_frontmatter",
        "plugin_host_call(documents.query, full metadata)",
        query_samples,
        None,
        serde_json::json!({"docs": doc_count}),
    );

    // 16. Bulk trash + empty_trash (50 docs)
    let trash_count = 50usize.min(docs.len());
    for doc in docs.iter().rev().take(trash_count) {
        alice.trash_document(workspace, *doc, now()).unwrap();
    }
    server.sync(&mut alice).unwrap();
    let (purged, empty_took) = time(|| alice.empty_trash(workspace).unwrap());
    assert!(purged >= trash_count);
    server.sync(&mut alice).unwrap();
    emit_metric(
        "engine.empty_trash_50",
        "Engine::empty_trash(50 trashed docs)",
        vec![empty_took],
        None,
        serde_json::json!({"docs": trash_count}),
    );

    // 16b. Full Document CRUD lifecycle: create -> edit -> rename -> move -> trash -> restore (n=20)
    {
        let target_folder = alice
            .create_document(workspace, "CRUD Folder", KIND_FOLDER, None, now())
            .unwrap();
        server.sync(&mut alice).unwrap();

        for w in 0..2 {
            let d = alice
                .create_document(
                    workspace,
                    &format!("WarmCRUD {w}"),
                    KIND_MARKDOWN,
                    None,
                    now(),
                )
                .unwrap();
            alice
                .set_document_text(workspace, d, "# Warm\n\nBody", now())
                .unwrap();
            alice
                .rename_document(workspace, d, "WarmCRUD Renamed", now())
                .unwrap();
            alice
                .move_document(workspace, d, Some(target_folder), now())
                .unwrap();
            alice.trash_document(workspace, d, now()).unwrap();
            alice.restore_document(workspace, d, now()).unwrap();
            server.sync(&mut alice).unwrap();
        }

        let mut crud_samples = Vec::with_capacity(20);
        for i in 0..20 {
            let (_, took) = time(|| {
                let d = alice
                    .create_document(
                        workspace,
                        &format!("CRUD Doc {i}"),
                        KIND_MARKDOWN,
                        None,
                        now(),
                    )
                    .unwrap();
                alice
                    .set_document_text(workspace, d, "# CRUD\n\nLifecycle test body.", now())
                    .unwrap();
                alice
                    .rename_document(workspace, d, &format!("CRUD Doc {i} Renamed"), now())
                    .unwrap();
                alice
                    .move_document(workspace, d, Some(target_folder), now())
                    .unwrap();
                alice.trash_document(workspace, d, now()).unwrap();
                alice.restore_document(workspace, d, now()).unwrap();
                black_box(d);
            });
            server.sync(&mut alice).unwrap();
            crud_samples.push(took);
        }
        emit_metric(
            "engine.document_crud_lifecycle",
            "Engine full document CRUD (create+edit+rename+move+trash+restore)",
            crud_samples,
            None,
            serde_json::json!({"ops": 6}),
        );
    }

    // 17. Engine::open() warm-pagecache reopen (drop previous Engine BEFORE opening next!)
    drop(alice);
    let mut reopen_samples = Vec::with_capacity(5);
    for _ in 0..5 {
        let (eng, took) = time(|| open_engine(&alice_db, &alice_key));
        reopen_samples.push(took);
        drop(eng);
    }
    let mut alice = open_engine(&alice_db, &alice_key);
    let db_bytes = std::fs::metadata(&alice_db).map(|m| m.len()).unwrap_or(0);
    emit_metric(
        "engine.reopen_store_v2",
        "Engine::open() warm-pagecache reopen v2 store",
        reopen_samples,
        None,
        serde_json::json!({"docs": doc_count, "db_bytes": db_bytes}),
    );

    // 18. Scaling curve for Engine::open() (N=60 vs N=240 -> 4x ratio detects O(N^2)!)
    let measure_reopen_at = |n_docs: usize| -> f64 {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("scale.db");
        let mut srv = LocalServer::default();
        let (mut eng, _, key) = person(&mut srv, &db);
        let ws = eng.create_workspace("Scale", now()).unwrap();
        srv.sync(&mut eng).unwrap();
        for i in 0..n_docs {
            let d = eng
                .create_document(ws, &format!("S{i}"), KIND_MARKDOWN, None, now())
                .unwrap();
            eng.set_document_text(ws, d, "Small note body for scaling curve.", now())
                .unwrap();
        }
        srv.sync(&mut eng).unwrap();
        drop(eng);
        // 1 warmup + 5 samples, strictly dropping prior handle before reopening.
        drop(open_engine(&db, &key));
        let mut s = Vec::with_capacity(5);
        for _ in 0..5 {
            let (e, t) = time(|| open_engine(&db, &key));
            s.push(t);
            drop(e);
        }
        s.sort();
        ms(s[2])
    };
    let reopen_n = measure_reopen_at(60);
    let reopen_4n = measure_reopen_at(240);
    let reopen_ratio = if reopen_n > 0.0 {
        reopen_4n / reopen_n
    } else {
        1.0
    };
    emit_scalar(
        "engine.reopen_scaling_4x",
        "Engine::open() t(240 docs)/t(60 docs) ratio (~4x=O(N), ~16x=O(N^2))",
        "ratio",
        reopen_ratio,
        None,
        serde_json::json!({
            "t_60_ms": (reopen_n * 100.0).round() / 100.0,
            "t_240_ms": (reopen_4n * 100.0).round() / 100.0,
            "scaling_ratio": (reopen_ratio * 100.0).round() / 100.0
        }),
    );

    // 19. Uncached workspace catch-up for a newly added member (Carol)
    let carol_log = alice.account_log(&c).unwrap().clone();
    alice
        .add_member(workspace, &carol_log, editor, now())
        .unwrap();
    server.sync(&mut alice).unwrap();
    let (_, took) = time(|| {
        server.sync(&mut carol).unwrap();
        let text = carol.document_text(workspace, big).unwrap();
        assert!(text.len() >= big_len);
    });
    emit_metric(
        "engine.uncached_workspace_catchup",
        "New member in-memory catch-up incl. 100 KiB + 1 MiB",
        vec![took],
        None,
        serde_json::json!({"docs": doc_count, "big_bytes": big_len}),
    );

    // 20. L1_core Native counterparts matching tests/perf/web.rs (for Native vs WASM parity)
    //     Uses identical warmups and batched sub-ms sampling (10 ops/sample x 20 samples).
    {
        let pqc_dir = tempfile::tempdir().unwrap();
        // Warmup 1 create_account, then measure 5 fresh DBs so n=5 (not n=1).
        {
            let mut w_eng = open_engine(
                &pqc_dir.path().join("pqc_warm.db"),
                &DatabaseKey::generate().unwrap(),
            );
            let _ = black_box(w_eng.create_account(1_700_000_000_000).unwrap());
        }
        let mut create_acct_samples = Vec::with_capacity(5);
        for k in 0..5 {
            let mut eng_k = open_engine(
                &pqc_dir.path().join(format!("pqc_acct_{k}.db")),
                &DatabaseKey::generate().unwrap(),
            );
            create_acct_samples.push(time(|| eng_k.create_account(1_700_000_000_000).unwrap()).1);
        }
        emit_metric(
            "engine.create_account_pqc",
            "Native ML-DSA-87 + ML-KEM-1024 create_account + SQLCipher commit",
            create_acct_samples,
            None,
            serde_json::json!({"journal_mode": "wal"}),
        );

        let pqc_db = pqc_dir.path().join("pqc_parity.db");
        let pqc_key = DatabaseKey::generate().unwrap();
        let mut eng = open_engine(&pqc_db, &pqc_key);
        eng.create_account(1_700_000_000_000).unwrap();

        // Warmup 3 batches (30 docs) before timing 20 batches (200 docs).
        for batch in 0..23 {
            let (_, took) = time(|| {
                eng.store_mut()
                    .transaction(|tx| -> Result<(), refmd_engine::Error> {
                        for i in 0..10 {
                            let idx = batch * 10 + i;
                            let body = format!(
                                "# OPFS Note {idx}\n\nEncrypted collaborative Markdown document {idx} with quarterly encryption audit.\n"
                            );
                            tx.execute(
                                "INSERT INTO search (title, body, tags, workspace, resource) VALUES (?1, ?2, '', ?3, ?4)",
                                rusqlite::params![
                                    format!("OPFS Note {idx}"),
                                    body,
                                    vec![1u8; 16],
                                    (idx as u128).to_le_bytes().to_vec()
                                ],
                            )?;
                        }
                        Ok(())
                    })
                    .unwrap();
            });
            if batch >= 3 {
                // push below
                let _ = took;
            }
        }
        // Clean fresh 200-doc corpus with 3 warm batches + 20 timed batches.
        let mut insert_samples = Vec::with_capacity(20);
        for batch in 23..43 {
            let (_, took) = time(|| {
                eng.store_mut()
                    .transaction(|tx| -> Result<(), refmd_engine::Error> {
                        for i in 0..10 {
                            let idx = batch * 10 + i;
                            let body = format!(
                                "# OPFS Note {idx}\n\nEncrypted collaborative Markdown document {idx} with quarterly encryption audit.\n"
                            );
                            tx.execute(
                                "INSERT INTO search (title, body, tags, workspace, resource) VALUES (?1, ?2, '', ?3, ?4)",
                                rusqlite::params![
                                    format!("OPFS Note {idx}"),
                                    body,
                                    vec![1u8; 16],
                                    (idx as u128).to_le_bytes().to_vec()
                                ],
                            )?;
                        }
                        Ok(())
                    })
                    .unwrap();
            });
            insert_samples.push(took);
        }
        emit_metric(
            "engine.fts_insert_10docs",
            "Native SQLCipher WAL transaction inserting 10 FTS5 docs",
            insert_samples,
            None,
            serde_json::json!({"docs": 200, "journal_mode": "wal"}),
        );

        // Warmup + 20 samples of 10 batched searches each (avoids sub-ms clock jitter).
        for _ in 0..5 {
            black_box(
                refmd_engine::document::search(eng.store().connection(), "encryption audit")
                    .unwrap(),
            );
        }
        let mut fts_samples = Vec::with_capacity(20);
        for _ in 0..20 {
            let (_, took) = time(|| {
                for _ in 0..10 {
                    let hits = black_box(
                        refmd_engine::document::search(
                            eng.store().connection(),
                            "encryption audit",
                        )
                        .unwrap(),
                    );
                    assert!(!hits.is_empty());
                }
            });
            fts_samples.push(took / 10);
        }
        emit_metric(
            "engine.fts_search_200docs",
            "Native SQLCipher WAL FTS5 trigram search (per-query, 10x batched)",
            fts_samples,
            None,
            serde_json::json!({"docs": 200, "batch": 10, "journal_mode": "wal"}),
        );

        for _ in 0..5 {
            let _ = black_box(eng.device_scope());
        }
        let mut scope_samples = Vec::with_capacity(20);
        for _ in 0..20 {
            let (_, took) = time(|| {
                for _ in 0..10 {
                    let _ = black_box(eng.device_scope());
                }
            });
            scope_samples.push(took / 10);
        }
        emit_metric(
            "engine.device_scope_pqc",
            "Native Engine::device_scope() (per-call, 10x batched)",
            scope_samples,
            None,
            serde_json::json!({"batch": 10}),
        );
    }

    // 21. Peak process RSS (Linux VmHWM)
    if let Some(rss) = read_peak_rss_bytes() {
        emit_scalar(
            "engine.rss_peak_bytes",
            "Peak resident set size (VmHWM) of engine benchmark process",
            "bytes",
            rss as f64,
            None,
            serde_json::json!({"rss_mib": (rss as f64 / 1_048_576.0 * 10.0).round() / 10.0}),
        );
    }
}

// ---------------------------------------------------------------------------
// Measurements through a running server. They need:
