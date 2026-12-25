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
    // over all of them: 10,000 resources in all.
    let started = Instant::now();
    let mut folders = Vec::new();
    for i in 0..100 {
        folders.push(
            alice
                .create_document(workspace, &format!("Folder {i}"), KIND_FOLDER, None, now())
                .unwrap(),
        );
    }
    for i in 0..200 {
        let parent = folders[i % 20];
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
    let total: usize = std::env::var("REFMD_PERF_DOCUMENTS")
        .map(|count| count.parse().unwrap())
        .unwrap_or(10_000);
    let mut batch_started = Instant::now();
    for i in 0..(total - folders.len()) {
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
        engine
            .store_mut()
            .transaction(|transaction| -> Result<(), refmd_engine::Error> {
                for (resource, title, kind, parent, body) in &rows {
                    transaction.execute(
                        "INSERT INTO search (title, body, tags, workspace, resource)
                         VALUES (?1, ?2, '', ?3, ?4)",
                        rusqlite::params![title, body, workspace.0.to_vec(), resource.0.to_vec()],
                    )?;
                    transaction.execute(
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
                    )?;
                }
                Ok(())
            })
            .unwrap()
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
