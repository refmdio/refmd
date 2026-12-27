use super::*;

// ---------------------------------------------------------------------------
// Server-free measurements: search, opening documents, and key replacement
// over a workspace of 10,000 resources.

#[test]
#[ignore = "a measurement; run with --ignored --release"]
fn workspace_of_ten_thousand_resources() {
    let directory = tempfile::tempdir().unwrap();
    let mut rng = Rng(0x5eed_1234_abcd_0001);
    let corpus = Corpus::new(&mut rng);
    let mut server = LocalServer::default();
    let (mut alice, _a, alice_key) = person(&mut server, &directory.path().join("alice.db"));
    let (mut bob, b, _) = person(&mut server, &directory.path().join("bob.db"));
    learn(&mut alice, &bob);

    let workspace = alice.create_workspace("Perf", now()).unwrap();
    server.sync(&mut alice).unwrap();
    let editor = role(&alice, workspace, "Editor");
    let bob_log = alice.account_log(&b).unwrap().clone();
    alice
        .add_member(workspace, &bob_log, editor, now())
        .unwrap();
    server.sync(&mut alice).unwrap();

    // 100 folders, of which 20 hold 10 subfolders each, and documents spread
    // over all of them: 10,000 resources in full mode (scaled in quick mode).
    let full = is_full_mode();
    let mode_str = if full { "full" } else { "quick" };
    let total: usize = std::env::var("REFMD_PERF_DOCUMENTS")
        .map(|count| count.parse().unwrap())
        .unwrap_or(if full { 10_000 } else { 400 });
    let top_folders = if total >= 1_000 { 100 } else { 10 };
    let sub_folders = if total >= 1_000 { 200 } else { 20 };

    let started = Instant::now();
    let mut folders = Vec::new();
    for i in 0..top_folders {
        folders.push(
            alice
                .create_document(workspace, &format!("Folder {i}"), KIND_FOLDER, None, now())
                .unwrap(),
        );
    }
    for i in 0..sub_folders {
        let parent = folders[i % (top_folders / 5).max(1)];
        folders.push(
            alice
                .create_document(
                    workspace,
                    &format!("Subfolder {i}"),
                    KIND_FOLDER,
                    Some(parent),
                    now(),
                )
                .unwrap(),
        );
    }
    let mut documents = Vec::new();
    let mut create = Vec::new();
    let mut body_bytes = 0usize;
    let mut batch_started = Instant::now();
    for i in 0..total.saturating_sub(folders.len()) {
        if i > 0 && i % 1000 == 0 {
            println!(
                "  {i} documents; the last 1,000 took {:.1} s",
                batch_started.elapsed().as_secs_f64()
            );
            batch_started = Instant::now();
        }
        let parent = folders[rng.below(folders.len())];
        let size = 1024 + rng.below(5 * 1024);
        let text = corpus.document(&mut rng, i, size);
        body_bytes += text.len();
        if i == 400 {
            phase("create", true);
        }
        if i == 500 {
            phase("create", false);
        }
        let ((), took) = time(|| {
            let document = alice
                .create_document(
                    workspace,
                    &format!("Notes {i} {}", corpus.word(&mut rng)),
                    KIND_MARKDOWN,
                    Some(parent),
                    now(),
                )
                .unwrap();
            alice
                .set_document_text(workspace, document, &text, now())
                .unwrap();
            documents.push(document);
        });
        create.push(took);
    }
    println!(
        "created {} folders and {} documents ({:.1} KiB average body) in {:.1} s",
        folders.len(),
        documents.len(),
        body_bytes as f64 / documents.len() as f64 / 1024.0,
        started.elapsed().as_secs_f64()
    );
    report("create a document with its text (local)", create);

    phase("evaluate", true);
    let (_, took) = time(|| server.sync(&mut alice).unwrap());
    phase("evaluate", false);
    println!(
        "server evaluation of the submissions creating them (core, in memory): {:.1} s",
        took.as_secs_f64()
    );

    // (a) Search across 10,000 documents.
    let queries = [
        ("reviewed", "word in every document"),
        ("encryption audit", "phrase in 1% of documents"),
        ("zanzibarquux", "word in one document"),
        ("notfoundanywhere", "no match"),
        ("暗号化", "Japanese, in 20% of documents"),
        ("No", "two characters (titles only)"),
    ];
    for (query, label) in queries {
        let mut engine_samples = Vec::new();
        let mut index_samples = Vec::new();
        let mut hits = 0;
        for _ in 0..20 {
            let (result, took) = time(|| alice.search(query).unwrap());
            hits = result.len();
            engine_samples.push(took);
            if query.chars().count() >= 3 {
                let (_, took) = time(|| {
                    refmd_engine::document::search(alice.store().connection(), query).unwrap()
                });
                index_samples.push(took);
            }
        }
        if query == "encryption audit" {
            emit_metric(
                "engine.scale_10k_search",
                &format!("Engine::search({query:?}) across {total} resources ({mode_str})"),
                engine_samples.clone(),
                Some(200.0),
                serde_json::json!({
                    "resource_count": total,
                    "mode": mode_str,
                    "query": query,
                    "hits": hits,
                }),
            );
        }
        report(
            &format!("search {query:?} ({label}), {hits} hits"),
            engine_samples,
        );
        if !index_samples.is_empty() {
            report("  of which the trigram index query", index_samples);
        }
    }
    let (_, took) = time(|| alice.documents(workspace).unwrap());
    println!("list the documents of the workspace: {:.2} ms", ms(took));

    // (b) Opening a cached document of 100 KiB, after reopening the store.
    let big = alice
        .create_document(workspace, "Large", KIND_MARKDOWN, None, now())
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
    let size = alice.document_text(workspace, big).unwrap().len();
    let ((), took) = time(|| {
        alice
            .set_document_text(
                workspace,
                big,
                &format!("{}.", alice.document_text(workspace, big).unwrap()),
                now(),
            )
            .map(|_| ())
            .unwrap()
    });
    println!(
        "append one character to the 100 KiB document through set_document_text: {:.1} ms",
        ms(took)
    );
    let size = size + 1;
    drop(alice);
    phase("open", true);
    let (mut alice, took) = time(|| open_engine(&directory.path().join("alice.db"), &alice_key));
    phase("open", false);
    println!(
        "open the engine on a store of {total} resources: {:.1} ms",
        ms(took)
    );
    let mut open = Vec::new();
    for _ in 0..20 {
        let (text, took) = time(|| alice.document_text(workspace, big).unwrap());
        assert_eq!(text.len(), size);
        open.push(took);
    }
    report(
        &format!("open a cached document of {} KiB (400 edits)", size / 1024),
        open,
    );
    let mut edit = Vec::new();
    for i in 0..20 {
        let (_, took) = time(|| {
            alice
                .edit_document(workspace, big, now(), |document| {
                    document
                        .body()
                        .insert(i * 7, "x")
                        .map_err(|_| refmd_engine::Error::Internal("insert"))
                })
                .unwrap()
        });
        edit.push(took);
    }
    report("one keystroke in the 100 KiB document (local)", edit);
    server.sync(&mut alice).unwrap();

    // Bob catches up on the whole workspace once.
    phase("catch-up", true);
    let (_, took) = time(|| server.sync(&mut bob).unwrap());
    phase("catch-up", false);
    println!(
        "a member's first catch-up of the workspace ({total} resources): {:.1} s",
        took.as_secs_f64()
    );
    assert_eq!(bob.document_text(workspace, big).unwrap().len(), size + 20);

    // (e) Replacing every key of the workspace.
    let ((), build) = time(|| {
        alice
            .change_members(
                workspace,
                Intent::ReplaceKeys {
                    reason: KeyReplacementReason::Manual,
                },
                now(),
            )
            .unwrap()
    });
    let pending =
        refmd_engine::outbox::pending(alice.store().connection(), Scope::Workspace(workspace))
            .unwrap();
    let encoded: usize = pending
        .iter()
        .map(|item| refmd_protocol::wire::encode(&item.submission).len())
        .sum();
    let ((), evaluate) = time(|| {
        server
            .flush(&mut alice, Scope::Workspace(workspace))
            .unwrap()
    });
    phase("receive-keys", true);
    let (_, receive) = time(|| server.sync(&mut bob).unwrap());
    phase("receive-keys", false);
    println!(
        "replace every key of {total} resources: build and sign {:.0} ms, server evaluation {:.0} ms, \
         a member's verification and unwrapping {:.0} ms ({:.1} MB)",
        ms(build),
        ms(evaluate),
        ms(receive),
        encoded as f64 / 1e6
    );
    emit_metric(
        "engine.scale_10k_key_rotation",
        &format!("Replace every key of {total} resources ({mode_str})"),
        vec![build + evaluate + receive],
        Some(2000.0),
        serde_json::json!({
            "resource_count": total,
            "mode": mode_str,
            "build_ms": (ms(build) * 100.0).round() / 100.0,
            "evaluate_ms": (ms(evaluate) * 100.0).round() / 100.0,
            "receive_ms": (ms(receive) * 100.0).round() / 100.0,
            "encoded_bytes": encoded,
        }),
    );
    assert!(
        bob.workspace(&workspace)
            .unwrap()
            .frozen_legacy_v1()
            .unwrap()
            .log()
            .current()
            .epoch()
            >= 1
    );
}

/// (c) Opening a document of 100 KiB that this device has not cached: a new
/// member catches up on a workspace holding it, with the server in memory.
#[test]
#[ignore = "a measurement; run with --ignored --release"]
fn uncached_document_of_100_kib() {
    let directory = tempfile::tempdir().unwrap();
    let mut rng = Rng(0x5eed_1234_abcd_0002);
    let corpus = Corpus::new(&mut rng);
    let counts: Vec<usize> = std::env::var("REFMD_PERF_EDITS")
        .unwrap_or_else(|_| "40,400,2000".into())
        .split(',')
        .map(|count| count.trim().parse().unwrap())
        .collect();
    for edits in counts {
        let mut server = LocalServer::default();
        let (mut alice, _, _) = person(
            &mut server,
            &directory.path().join(format!("alice{edits}.db")),
        );
        let (mut bob, b, _) = person(
            &mut server,
            &directory.path().join(format!("bob{edits}.db")),
        );
        learn(&mut alice, &bob);
        let workspace = alice.create_workspace("Open", now()).unwrap();
        server.sync(&mut alice).unwrap();
        let document = alice
            .create_document(workspace, "Large", KIND_MARKDOWN, None, now())
            .unwrap();
        grow_document(
            &mut alice,
            workspace,
            document,
            &corpus,
            &mut rng,
            100 * 1024,
            edits,
        );
        // Alice's changes come back from the server, after which her client
        // writes a snapshot and sends it with its next submission.
        server.sync(&mut alice).unwrap();
        let editor = role(&alice, workspace, "Editor");
        let bob_log = alice.account_log(&b).unwrap().clone();
        alice
            .add_member(workspace, &bob_log, editor, now())
            .unwrap();
        server.sync(&mut alice).unwrap();
        let size = alice.document_text(workspace, document).unwrap().len();

        profile(true);
        let ((), took) = time(|| {
            server.sync(&mut bob).unwrap();
            assert_eq!(bob.document_text(workspace, document).unwrap().len(), size);
        });
        profile(false);
        println!(
            "open an uncached document of {} KiB made of {edits} update batches: {:.0} ms",
            size / 1024,
            ms(took)
        );
        emit_metric(
            &format!("engine.100kib_uncached_{edits}_edits"),
            &format!("Uncached 100 KiB doc catch-up ({edits} update batches)"),
            vec![took],
            if edits == 400 { Some(2000.0) } else { None },
            serde_json::json!({"bytes": size, "edits": edits}),
        );
    }
}

/// The work a device does to take in one remote edit of a document that
/// another editor makes: verifying, decrypting, importing, and storing it,
/// with the server in memory. With ten editors each sending five changes a
/// second, every device takes in about fifty a second.
#[test]
#[ignore = "a measurement; run with --ignored --release"]
fn taking_in_remote_edits() {
    let directory = tempfile::tempdir().unwrap();
    let mut rng = Rng(0x5eed_1234_abcd_0005);
    let corpus = Corpus::new(&mut rng);
    for size in [10 * 1024, 100 * 1024] {
        let mut server = LocalServer::default();
        let (mut alice, _, _) = person(&mut server, &directory.path().join(format!("a{size}.db")));
        let (mut bob, b, _) = person(&mut server, &directory.path().join(format!("b{size}.db")));
        learn(&mut alice, &bob);
        let workspace = alice.create_workspace("Edits", now()).unwrap();
        server.sync(&mut alice).unwrap();
        let editor = role(&alice, workspace, "Editor");
        let bob_log = alice.account_log(&b).unwrap().clone();
        alice
            .add_member(workspace, &bob_log, editor, now())
            .unwrap();
        server.sync(&mut alice).unwrap();
        let document = alice
            .create_document(workspace, "Shared", KIND_MARKDOWN, None, now())
            .unwrap();
        grow_document(&mut alice, workspace, document, &corpus, &mut rng, size, 10);
        server.sync(&mut alice).unwrap();
        server.sync(&mut bob).unwrap();
        let mut take_in = Vec::new();
        if size > 10 * 1024 {
            phase("take-in", true);
        }
        for i in 0..200 {
            alice
                .edit_document(workspace, document, now(), |document| {
                    document
                        .body()
                        .insert(i * 13 % (size - 100), "x")
                        .map_err(|_| refmd_engine::Error::Internal("insert"))
                })
                .unwrap();
            server
                .flush(&mut alice, Scope::Workspace(workspace))
                .unwrap();
            let (_, took) = time(|| {
                server
                    .catch_up(&mut bob, Scope::Workspace(workspace))
                    .unwrap()
            });
            take_in.push(took);
        }
        if size > 10 * 1024 {
            phase("take-in", false);
        }
        let size_kib = size / 1024;
        emit_metric(
            &format!("engine.remote_edit_isolated_{size_kib}kib"),
            &format!("Take in 1 remote edit ({size_kib} KiB doc, isolated)"),
            take_in,
            None,
            serde_json::json!({"bytes": size}),
        );
    }
}

/// (a) Search across 10,000 documents. The local tables are filled as
/// saving documents fills them (title, Markdown body, kind, and parent),
/// because creating 10,000 documents through the engine takes long; the
/// workspace measurement above checks the same queries over documents the
/// engine created.
#[test]
#[ignore = "a measurement; run with --ignored --release"]
fn search_ten_thousand_documents() {
    let directory = tempfile::tempdir().unwrap();
    let mut rng = Rng(0x5eed_1234_abcd_0003);
    let corpus = Corpus::new(&mut rng);
    let key = DatabaseKey::generate().unwrap();
    let mut engine = open_engine(&directory.path().join("search.db"), &key);
    engine.create_account(now()).unwrap();
    let workspace = Id([7; 16]);
    let random_id = |rng: &mut Rng| {
        let mut id = [0u8; 16];
        for chunk in id.chunks_mut(8) {
            chunk.copy_from_slice(&rng.next_u64().to_le_bytes());
        }
        Id(id)
    };
    let mut folders: Vec<Id> = Vec::new();
    let mut rows: Vec<(Id, String, &str, Option<Id>, String)> = Vec::new();
    for i in 0..300 {
        let id = random_id(&mut rng);
        let parent = (i >= 100).then(|| folders[i % 20]);
        folders.push(id);
        rows.push((
            id,
            format!("Folder {i}"),
            KIND_FOLDER,
            parent,
            String::new(),
        ));
    }
    let mut body_bytes = 0;
    for i in 0..9_700 {
        let size = 1024 + rng.below(5 * 1024);
        let body = corpus.document(&mut rng, i, size);
        body_bytes += body.len();
        let parent = folders[rng.below(folders.len())];
        let title = format!("Notes {i} {}", corpus.word(&mut rng));
        rows.push((
            random_id(&mut rng),
            title,
            KIND_MARKDOWN,
            Some(parent),
            body,
        ));
    }
    let ((), took) = time(|| {
        let transaction = engine.store().connection().unchecked_transaction().unwrap();
        for (resource, title, kind, parent, body) in &rows {
            transaction
                .execute(
                    "INSERT INTO search (title, body, tags, workspace, resource)
                         VALUES (?1, ?2, '', ?3, ?4)",
                    rusqlite::params![title, body, workspace.0.to_vec(), resource.0.to_vec()],
                )
                .unwrap();
            transaction
                .execute(
                    "INSERT INTO documents (workspace, resource, title, kind, parent, search_rowid)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    rusqlite::params![
                        workspace.0.to_vec(),
                        resource.0.to_vec(),
                        title,
                        kind,
                        parent.map(|parent| parent.0.to_vec()),
                        transaction.last_insert_rowid()
                    ],
                )
                .unwrap();
        }
        transaction.commit().unwrap();
    });
    println!(
        "indexed 10,000 resources ({:.1} KiB average body, {:.1} MiB) in {:.1} s",
        body_bytes as f64 / 9_700.0 / 1024.0,
        body_bytes as f64 / 1_048_576.0,
        took.as_secs_f64()
    );
    let queries = [
        ("reviewed", "word in every document"),
        ("encryption audit", "phrase in 1% of documents"),
        ("zanzibarquux", "word in one document"),
        ("notfoundanywhere", "no match"),
        ("暗号化", "Japanese, in 20% of documents"),
        ("No", "two characters (titles only)"),
    ];
    for (query, label) in queries {
        let mut engine_samples = Vec::new();
        let mut index_samples = Vec::new();
        let mut hits = 0;
        for _ in 0..20 {
            let (result, took) = time(|| engine.search(query).unwrap());
            hits = result.len();
            engine_samples.push(took);
            if query.chars().count() >= 3 {
                let (_, took) = time(|| {
                    refmd_engine::document::search(engine.store().connection(), query).unwrap()
                });
                index_samples.push(took);
            }
        }
        let query_key = match query {
            "reviewed" => "reviewed",
            "encryption audit" => "phrase_1pct",
            "zanzibarquux" => "unique",
            "notfoundanywhere" => "nomatch",
            "暗号化" => "japanese",
            _ => "short_title",
        };
        emit_metric(
            &format!("engine.10k_search_{query_key}"),
            &format!("Search 10k docs: {query:?} ({label}), {hits} hits"),
            engine_samples,
            Some(200.0),
            serde_json::json!({"docs": 10_000, "hits": hits}),
        );
        if !index_samples.is_empty() {
            report("  of which the trigram index query", index_samples);
        }
    }
    let mut listing = Vec::new();
    for _ in 0..10 {
        listing.push(time(|| engine.documents(workspace).unwrap()).1);
    }
    emit_metric(
        "engine.10k_documents_list",
        "Engine::documents() on 10,000 resources",
        listing,
        None,
        serde_json::json!({"docs": 10_000}),
    );
    let mut all = Vec::new();
    for _ in 0..10 {
        all.push(time(|| engine.all_documents(workspace).unwrap()).1);
    }
    report("  of which reading the rows (all_documents)", all);
}

/// Steady-state `Engine::open` on a 20,000-object v2 workspace store
/// (`ResourceKeysV2` + `UpdateBatchV2` + `SnapshotV2` with full ML-DSA-87
/// signature wire sizes), verifying both uncheckpointed first-open migration
/// (`Engine::open_with_progress`) and checkpointed O(1) reopen latency plus
/// zero full table scans in SQLite `EXPLAIN QUERY PLAN`.
#[test]
#[ignore = "a measurement; run with --ignored --release"]
fn reopen_twenty_thousand_objects() {
    use refmd_protocol::federation::{
        ContentHeaderV2, ResourceKeysV2, SnapshotContentV2, UpdateBatchContentV2,
        build_resource_key_item_v2,
    };
    use refmd_protocol::suite::{SignatureSuite, signature};
    use refmd_protocol::sync::{AnyObject, ObjectType};
    use refmd_protocol::wire::{Hash, Signed, encode};

    let full = is_full_mode();
    let mode_str = if full { "full" } else { "quick" };
    let total_objects: usize = if full { 20_000 } else { 2_000 };
    let resource_count: usize = if full { 2_000 } else { 200 };
    const RESOURCES_PER_KEY_BATCH: usize = 100;

    let directory = tempfile::tempdir().unwrap();
    let db_path = directory.path().join("reopen_20k.db");
    let mut server = LocalServer::default();
    let (mut alice, _account, db_key) = person(&mut server, &db_path);
    let workspace = alice.create_workspace("Scale20k", now()).unwrap();
    server.sync(&mut alice).unwrap();

    // Create one real signed document + edit + profile + comment + attachment
    // so we can extract a valid v2 signer, workspace key, AEAD ciphertext header,
    // and 4,627-byte ML-DSA-87 signature AND benchmark realistic hot queries!
    alice.set_display_name("Alice Scale", now()).unwrap();
    let seed_doc = alice
        .create_document(workspace, "Seed Doc", KIND_MARKDOWN, None, now())
        .unwrap();
    alice
        .set_document_text(workspace, seed_doc, "Seed body for 20k benchmark.", now())
        .unwrap();
    alice
        .post_comment(
            workspace,
            seed_doc,
            None,
            Some(0..9),
            "Scale comment",
            now(),
        )
        .unwrap();
    let _ = alice
        .add_named_attachment(workspace, seed_doc, "note.txt", b"hello attachment", now())
        .unwrap();
    let pending_chunks = alice.pending_chunks().unwrap();
    for ch in pending_chunks {
        alice
            .chunk_uploaded(ch.workspace, ch.attachment, ch.index, now())
            .unwrap();
    }
    refmd_engine::testing::maintain_workspace(&mut alice, workspace, now()).unwrap();
    server.sync(&mut alice).unwrap();

    let base_cursor = alice.cursor(Scope::Workspace(workspace)).unwrap();
    let head = alice.workspace(&workspace).unwrap().dag().current_heads();
    let wk_id = *alice
        .workspace(&workspace)
        .unwrap()
        .current_state()
        .active_workspace_keys
        .iter()
        .next()
        .unwrap();
    let wk = alice
        .load_workspace_key(workspace, wk_id)
        .unwrap()
        .expect("active workspace key");
    let acct_id = alice.account().unwrap().unwrap();
    let acct_seq = alice.account_log(&acct_id).unwrap().sequence();
    let (template_sig, template_ct, signer_cert) = {
        let raw: Vec<u8> = alice
            .store()
            .connection()
            .query_row(
                "SELECT object FROM objects WHERE scope_kind = 1 AND scope_id = ?1 AND object_type = ?2 LIMIT 1",
                rusqlite::params![
                    workspace.0.as_slice(),
                    ObjectType::UpdateBatchV2.value() as i64
                ],
                |row| row.get(0),
            )
            .unwrap();
        let obj: refmd_protocol::sync::Object = refmd_protocol::wire::decode(&raw).unwrap();
        let Ok(AnyObject::UpdateBatchV2(ub)) = obj.parse() else {
            panic!("expected UpdateBatchV2");
        };
        (
            ub.signature,
            ub.tbs.ciphertext,
            ub.tbs.header.signer.certificate,
        )
    };
    let signer = refmd_protocol::federation::SignerV2 {
        authorization: head,
        account_sequence: acct_seq,
        certificate: signer_cert,
    };

    // Build deterministic resource IDs and content-addressed ResourceKeyItemV2s.
    let helper_sk = signature::SigningKey::generate(SignatureSuite::MlDsa87).unwrap();
    let rk_secret = [0x5a; 32];
    let mut resources: Vec<(Id, Hash)> = Vec::with_capacity(resource_count);
    let mut key_batches: Vec<refmd_protocol::sync::Object> =
        Vec::with_capacity(resource_count / RESOURCES_PER_KEY_BATCH);

    for chunk_idx in 0..(resource_count / RESOURCES_PER_KEY_BATCH) {
        let mut items = Vec::with_capacity(RESOURCES_PER_KEY_BATCH);
        for offset in 0..RESOURCES_PER_KEY_BATCH {
            let idx = chunk_idx * RESOURCES_PER_KEY_BATCH + offset;
            let mut id_bytes = [0u8; 16];
            id_bytes[0..8].copy_from_slice(&(idx as u64 + 1).to_le_bytes());
            id_bytes[8..16].copy_from_slice(&0x20_000_u64.to_le_bytes());
            let res_id = Id(id_bytes);
            let item = build_resource_key_item_v2(
                workspace,
                res_id,
                wk_id,
                &wk,
                &rk_secret,
                &[],
                &signer_cert,
                idx as u32,
                0,
            )
            .unwrap();
            resources.push((res_id, item.key_id));
            items.push(item);
        }
        let mut rk_batch =
            ResourceKeysV2::sign(workspace, wk_id, signer.clone(), items, &helper_sk).unwrap();
        rk_batch.batch.signature = template_sig.clone();
        key_batches.push(AnyObject::ResourceKeysV2(rk_batch).to_object());
    }

    let existing_count: usize = alice
        .store()
        .connection()
        .query_row(
            "SELECT count(*) FROM objects WHERE scope_kind = 1 AND scope_id = ?1",
            [workspace.0.as_slice()],
            |row| row.get::<_, i64>(0),
        )
        .unwrap() as usize;
    let remaining_content = total_objects - existing_count - key_batches.len();

    let mut update_ct = template_ct.clone();
    update_ct.ciphertext = vec![0xa5u8; 768];
    let mut snapshot_ct = template_ct;
    snapshot_ct.ciphertext = vec![0x5au8; 2048];
    let mut pos = base_cursor;

    // Seed all remaining objects in one transaction and clear `workspace_checkpoints`
    // so we first measure the uncheckpointed 20,000-object migration open!
    {
        let tx = alice.store().connection().unchecked_transaction().unwrap();
        {
            let mut ins = tx
                .prepare(
                    "INSERT INTO objects
                   (scope_kind, scope_id, position, part, object_type, stored_at, resource, status, unread, object)
                 VALUES (1, ?1, ?2, 0, ?3, 1700000000000, ?4, 1, 0, ?5)",
                )
                .unwrap();
            for kb in &key_batches {
                pos += 1;
                ins.execute(rusqlite::params![
                    workspace.0.as_slice(),
                    pos as i64,
                    kb.object_type.value() as i64,
                    Option::<&[u8]>::None,
                    encode(kb),
                ])
                .unwrap();
            }
            for i in 0..remaining_content {
                pos += 1;
                let (res_id, rk_id) = resources[i % resources.len()];
                let seq = (i / resources.len()) as u64 + 1;
                let header = ContentHeaderV2 {
                    workspace,
                    resource: res_id,
                    resource_key_id: rk_id,
                    signer: signer.clone(),
                    sequence: seq,
                };
                let obj = if i % 10 == 9 {
                    let snap: refmd_protocol::federation::SnapshotV2 = Signed {
                        tbs: SnapshotContentV2 {
                            header,
                            covers: Vec::new(),
                            ciphertext: snapshot_ct.clone(),
                        },
                        signature: template_sig.clone(),
                    };
                    AnyObject::SnapshotV2(snap).to_object()
                } else {
                    let upd: refmd_protocol::federation::UpdateBatchV2 = Signed {
                        tbs: UpdateBatchContentV2 {
                            header,
                            ciphertext: update_ct.clone(),
                        },
                        signature: template_sig.clone(),
                    };
                    AnyObject::UpdateBatchV2(upd).to_object()
                };
                ins.execute(rusqlite::params![
                    workspace.0.as_slice(),
                    pos as i64,
                    obj.object_type.value() as i64,
                    Some(res_id.0.as_slice()),
                    encode(&obj),
                ])
                .unwrap();
            }
        }
        tx.execute(
            "UPDATE cursors SET position = ?1 WHERE scope_kind = 1 AND scope_id = ?2",
            rusqlite::params![pos as i64, workspace.0.as_slice()],
        )
        .unwrap();
        tx.execute("DELETE FROM workspace_checkpoints", []).unwrap();
        tx.commit().unwrap();
    }
    drop(alice);

    // 1. Measure uncheckpointed first open (replays all 20,000 objects and writes checkpoint).
    let mut progress_log = Vec::new();
    let (migrated_engine, uncheckpointed_took) = time(|| {
        Engine::open_with_progress(Store::open(&db_path, &db_key).unwrap(), |pct| {
            progress_log.push(pct);
        })
        .unwrap()
    });
    assert_eq!(*progress_log.last().unwrap(), 100);
    assert!(
        progress_log.len() >= 10,
        "expected smooth progress milestones across 20k replay, got {progress_log:?}"
    );

    // Verify SQLite EXPLAIN QUERY PLAN for every startup query uses index/PK (0 full table scans!).
    {
        let conn = migrated_engine.store().connection();
        let total_rows: i64 = conn
            .query_row(
                "SELECT count(*) FROM objects WHERE scope_kind = 1 AND scope_id = ?1",
                [workspace.0.as_slice()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(total_rows as usize, total_objects);

        let startup_queries: &[(&str, &str, &[&str])] = &[
            (
                "loose_workspace_discovery_cte",
                "WITH RECURSIVE ws(id) AS (
                    SELECT (SELECT scope_id FROM objects WHERE scope_kind = 1 ORDER BY scope_id LIMIT 1)
                    UNION ALL
                    SELECT (SELECT scope_id FROM objects WHERE scope_kind = 1 AND scope_id > ws.id ORDER BY scope_id LIMIT 1)
                    FROM ws WHERE ws.id IS NOT NULL
                ) SELECT id FROM ws WHERE id IS NOT NULL",
                &["scope_kind=", "scope_id>"],
            ),
            (
                "delta_covering_count",
                "SELECT count(*) FROM objects WHERE scope_kind = 1 AND scope_id = X'00' AND position > 20000",
                &["scope_kind=", "scope_id=", "position>"],
            ),
            (
                "pending_guard",
                "SELECT 1 FROM objects INDEXED BY objects_pending WHERE scope_kind = 1 AND scope_id = X'00' AND status = 0 AND position <= 20000 LIMIT 1",
                &["objects_pending", "scope_kind=", "scope_id="],
            ),
            (
                "ahead_of_cursor_guard",
                "SELECT 1 FROM objects WHERE scope_kind = 1 AND scope_id = X'00' AND position > 20000 LIMIT 1",
                &["scope_kind=", "scope_id=", "position>"],
            ),
            (
                "delta_replay_stream",
                "SELECT object FROM objects WHERE scope_kind = 1 AND scope_id = X'00' AND status = 1 AND position > 20000 ORDER BY position, part",
                &["scope_kind=", "scope_id=", "position>"],
            ),
            (
                "type_filtered_scope_lookup",
                "SELECT position, object, status FROM objects WHERE scope_kind = 1 AND scope_id = X'00' AND object_type = 30 ORDER BY position, part",
                &["objects_by_scope_type_pos_all", "scope_kind=", "scope_id=", "object_type="],
            ),
            (
                "resource_filtered_comments_lookup",
                "SELECT position, part, object FROM objects WHERE scope_kind = 1 AND scope_id = X'00' AND resource = X'01' AND object_type IN (16, 44) AND status = 1",
                &["objects_by_resource_type_pos", "scope_kind=", "scope_id=", "resource=", "object_type=", "status="],
            ),
        ];
        for (label, sql, required) in startup_queries {
            let (is_bad, plan) = sqlite_plan_has_scan(conn, sql, required);
            assert!(
                !is_bad,
                "query {label} failed index/sort plan check: {plan}"
            );
        }
    }
    assert_eq!(
        migrated_engine
            .workspace(&workspace)
            .unwrap()
            .active_resource_key_ids(&resources[0].0)
            .len(),
        1
    );
    drop(migrated_engine);

    // 2. Measure steady-state checkpointed `Engine::open` on the 20,000-object store!
    drop(open_engine(&db_path, &db_key)); // 1 warmup
    let mut reopen_samples = Vec::with_capacity(7);
    for _ in 0..7 {
        let (eng, took) = time(|| open_engine(&db_path, &db_key));
        assert_eq!(eng.workspaces().unwrap().len(), 1);
        assert_eq!(
            eng.document_text(workspace, seed_doc).unwrap(),
            "Seed body for 20k benchmark."
        );
        assert_eq!(
            eng.workspace(&workspace)
                .unwrap()
                .active_resource_key_ids(&resources[resource_count - 1].0)
                .len(),
            1
        );
        reopen_samples.push(took);
        drop(eng);
    }
    let db_bytes = std::fs::metadata(&db_path).map(|m| m.len()).unwrap_or(0);
    let checkpointed_p50_ms = emit_metric(
        "engine.scale_20k_reopen",
        &format!(
            "Engine::open() steady-state reopen on {total_objects}-object v2 store ({mode_str})"
        ),
        reopen_samples,
        None,
        serde_json::json!({
            "objects": total_objects,
            "resource_count": resource_count,
            "mode": mode_str,
            "db_bytes": db_bytes,
            "uncheckpointed_first_open_ms": (ms(uncheckpointed_took) * 100.0).round() / 100.0,
        }),
    );
    println!(
        "{total_objects}-object Engine::open ({:.1} MiB SQLCipher DB): uncheckpointed {:.2} ms -> checkpointed p50 {:.2} ms ({:.1}x speedup)",
        db_bytes as f64 / 1_048_576.0,
        ms(uncheckpointed_took),
        checkpointed_p50_ms,
        ms(uncheckpointed_took) / checkpointed_p50_ms.max(0.01)
    );

    // 3. Combined hot query sweep against the 20,000-object store (`engine.queries_20k_objects`):
    //    `workspaces` + `person_name` + `notifications` + `comments` + `audit_log` +
    //    `workspace_attachments` + `missing_accounts`.
    let query_engine = open_engine(&db_path, &db_key);
    for _ in 0..2 {
        assert_eq!(query_engine.workspaces().unwrap().len(), 1);
        assert_eq!(
            query_engine.person_name(acct_id).as_deref(),
            Some("Alice Scale")
        );
        let _ = query_engine.notifications().unwrap();
        assert_eq!(query_engine.comments(workspace, seed_doc).unwrap().len(), 1);
        let _ = query_engine.audit_log(workspace).unwrap();
        assert_eq!(
            query_engine.workspace_attachments(workspace).unwrap().len(),
            1
        );
        assert!(query_engine.missing_accounts(workspace).unwrap().is_empty());
    }
    let mut query_samples = Vec::with_capacity(15);
    for _ in 0..15 {
        let (_, took) = time(|| {
            std::hint::black_box(query_engine.workspaces().unwrap());
            std::hint::black_box(query_engine.person_name(acct_id));
            std::hint::black_box(query_engine.notifications().unwrap());
            std::hint::black_box(query_engine.comments(workspace, seed_doc).unwrap());
            std::hint::black_box(query_engine.audit_log(workspace).unwrap());
            std::hint::black_box(query_engine.workspace_attachments(workspace).unwrap());
            std::hint::black_box(query_engine.missing_accounts(workspace).unwrap());
        });
        query_samples.push(took);
    }
    emit_metric(
        "engine.queries_20k_objects",
        &format!(
            "Hot query sweep (workspaces+names+notifications+comments+audit+attachments+missing_accounts) on {total_objects}-object store ({mode_str})"
        ),
        query_samples,
        None,
        serde_json::json!({
            "objects": total_objects,
            "resource_count": resource_count,
            "mode": mode_str,
        }),
    );
}
