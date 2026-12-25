//! Pure-Rust WebAssembly + OPFS SQLCipher performance benchmarks running inside
//! a real browser Dedicated Worker via `wasm-bindgen-test-runner`.
//!
//! Matches the Native L1 parity scenarios in `crates/engine/tests/perf/main.rs`
//! (identical warmups, batching, and linear-interpolated quantiles).
//!
//! Run via:
//! ```text
//! mix refmd.perf run --suite web-wasm --save wasm-check
//! ```

#![cfg(target_arch = "wasm32")]

use std::hint::black_box;
use std::path::PathBuf;

use refmd_engine::Engine;
use refmd_engine::document::KIND_MARKDOWN;
use refmd_engine::store::{DatabaseKey, Store};
use refmd_engine::web::opfs;
use wasm_bindgen_test::*;

wasm_bindgen_test_configure!(run_in_dedicated_worker);

fn now_ms() -> f64 {
    if let Ok(perf) = js_sys::Reflect::get(&js_sys::global(), &"performance".into())
        && let Ok(now_fn) = js_sys::Reflect::get(&perf, &"now".into())
        && let Ok(func) = wasm_bindgen::JsCast::dyn_into::<js_sys::Function>(now_fn)
        && let Ok(val) = func.call0(&perf)
        && let Some(ms) = val.as_f64()
    {
        return ms;
    }
    js_sys::Date::now()
}

fn time_ms<T>(f: impl FnOnce() -> T) -> (T, f64) {
    let t0 = now_ms();
    let v = f();
    (v, (now_ms() - t0).max(0.0))
}

fn emit_wasm_metric(
    name: &str,
    label: &str,
    scenario: Option<&str>,
    vals: Vec<f64>,
    target_ms: Option<f64>,
    meta: serde_json::Value,
) {
    let spec = refmd_perf_support::MetricSpec {
        suite: "web-wasm",
        layer: "L1_core",
        perspective: "component",
        platform: "wasm",
        scenario,
        name,
        label,
        target: target_ms,
        meta,
    };
    let (record, _, _, _, _) = refmd_perf_support::build_samples_record(&spec, vals);
    console_log!("[perf-json] {record}");
}

#[wasm_bindgen_test]
async fn web_wasm_opfs_engine_benchmarks() {
    let t_boot = now_ms();
    opfs::install().await.unwrap();
    opfs::reserve(8).await.unwrap();
    let opfs_init_ms = (now_ms() - t_boot).max(0.0);
    emit_wasm_metric(
        "web.opfs_install",
        "Browser OPFS SAHPool install + reserve(8)",
        None,
        vec![opfs_init_ms],
        None,
        serde_json::json!({}),
    );

    let mut rand = [0u8; 8];
    getrandom::fill(&mut rand).unwrap();
    let suffix: String = rand.iter().map(|b| format!("{b:02x}")).collect();

    // 1. create_account_pqc: 1 warmup + 5 fresh OPFS DBs (matching Native n=5).
    {
        let mut w_eng = Engine::open(
            Store::open(
                &PathBuf::from(format!("/perf-w-{suffix}.db")),
                &DatabaseKey::generate().unwrap(),
            )
            .unwrap(),
        )
        .unwrap();
        let _ = black_box(w_eng.create_account(1_700_000_000_000).unwrap());
    }
    let mut create_acct_samples = Vec::with_capacity(5);
    for k in 0..5 {
        let db_k = PathBuf::from(format!("/perf-a-{suffix}-{k}.db"));
        let mut eng_k =
            Engine::open(Store::open(&db_k, &DatabaseKey::generate().unwrap()).unwrap()).unwrap();
        let (_, took) = time_ms(|| eng_k.create_account(1_700_000_000_000).unwrap());
        create_acct_samples.push(took);
    }
    emit_wasm_metric(
        "web.wasm_create_account_pqc",
        "WASM ML-DSA-87 + ML-KEM-1024 create_account + OPFS commit",
        Some("create_account_pqc"),
        create_acct_samples,
        None,
        serde_json::json!({"journal_mode": "opfs_rollback"}),
    );

    let db_path = PathBuf::from(format!("/perf-main-{suffix}.db"));
    let key = DatabaseKey::generate().unwrap();
    let mut engine = Engine::open(Store::open(&db_path, &key).unwrap()).unwrap();
    engine.create_account(1_700_000_000_000).unwrap();

    // 2. OPFS SQLCipher FTS5 insert: 3 warmup batches + 20 timed batches (matching Native).
    for batch in 0..23 {
        let (_, _) = time_ms(|| {
            engine
                .store_mut()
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
    }
    let mut insert_samples = Vec::with_capacity(20);
    for batch in 23..43 {
        let (_, took) = time_ms(|| {
            engine
                .store_mut()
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
    emit_wasm_metric(
        "web.opfs_fts_insert_10docs",
        "WASM OPFS SQLCipher transaction inserting 10 FTS5 docs",
        Some("fts_insert_10docs"),
        insert_samples,
        None,
        serde_json::json!({"docs": 200, "journal_mode": "opfs_rollback"}),
    );

    // 3. FTS5 search: 5 warmup + 20 samples of 10 batched queries (avoids sub-ms timer quantization).
    for _ in 0..5 {
        black_box(
            refmd_engine::document::search(engine.store().connection(), "encryption audit")
                .unwrap(),
        );
    }
    let mut search_samples = Vec::with_capacity(20);
    for _ in 0..20 {
        let (_, took) = time_ms(|| {
            for _ in 0..10 {
                let hits = black_box(
                    refmd_engine::document::search(engine.store().connection(), "encryption audit")
                        .unwrap(),
                );
                assert!(!hits.is_empty());
            }
        });
        search_samples.push(took / 10.0);
    }
    emit_wasm_metric(
        "web.opfs_fts_search_200docs",
        "WASM OPFS SQLCipher FTS5 trigram search (per-query, 10x batched)",
        Some("fts_search_200docs"),
        search_samples,
        None,
        serde_json::json!({"docs": 200, "batch": 10, "journal_mode": "opfs_rollback"}),
    );

    // 4. device_scope: 5 warmup + 20 samples of 10 batched calls.
    for _ in 0..5 {
        let _ = black_box(engine.device_scope());
    }
    let mut acct_samples = Vec::with_capacity(20);
    for _ in 0..20 {
        let (_, took) = time_ms(|| {
            for _ in 0..10 {
                let _ = black_box(engine.device_scope());
            }
        });
        acct_samples.push(took / 10.0);
    }
    emit_wasm_metric(
        "web.wasm_device_scope_pqc",
        "WASM Engine::device_scope() (per-call, 10x batched)",
        Some("device_scope_pqc"),
        acct_samples,
        None,
        serde_json::json!({"batch": 10}),
    );

    drop(engine);

    // 5. Multi-thousand-object OPFS checkpointed reopen + indexed query sweep (`web.opfs_reopen_checkpointed`).
    {
        use refmd_engine::{Id, Scope};
        use refmd_protocol::federation::{
            ContentHeaderV2, ResourceKeysV2, SnapshotContentV2, UpdateBatchContentV2,
            build_resource_key_item_v2,
        };
        use refmd_protocol::suite::{SignatureSuite, signature};
        use refmd_protocol::sync::{AnyObject, ObjectBatch, ObjectType, StoredObject};
        use refmd_protocol::wire::{Hash, Signed, decode, encode};

        const OPFS_TOTAL_OBJECTS: usize = 3_000;
        const OPFS_RESOURCES: usize = 300;
        const OPFS_PER_KEY_BATCH: usize = 100;

        opfs::reserve(4).await.unwrap();
        let cp_db = PathBuf::from(format!("/perf-cp-{suffix}.db"));
        let cp_key = DatabaseKey::generate().unwrap();
        let mut cp_eng = Engine::open(Store::open(&cp_db, &cp_key).unwrap()).unwrap();
        let acct_id = cp_eng.create_account(1_700_000_000_000).unwrap().account;
        let ws = cp_eng
            .create_workspace("OPFS Checkpointed", 1_700_000_000_001)
            .unwrap();
        let seed_doc = cp_eng
            .create_document(ws, "OPFS Seed", KIND_MARKDOWN, None, 1_700_000_000_002)
            .unwrap();
        cp_eng
            .set_document_text(
                ws,
                seed_doc,
                "Seed note in OPFS checkpoint benchmark.",
                1_700_000_000_003,
            )
            .unwrap();

        // Drain queued creation/document submissions into an ingested ObjectBatch
        // without requiring `test-support` (`LocalServer`).
        let queued =
            refmd_engine::outbox::pending(cp_eng.store().connection(), Scope::Workspace(ws))
                .unwrap();
        let mut pos = 0u64;
        let mut initial_stored = Vec::new();
        for item in &queued {
            for obj in &item.submission.objects {
                pos += 1;
                initial_stored.push(StoredObject {
                    position: pos,
                    stored: 1_700_000_000_010,
                    object: obj.clone(),
                });
            }
            refmd_engine::outbox::remove(cp_eng.store().connection(), item.id).unwrap();
        }
        cp_eng
            .ingest(
                Scope::Workspace(ws),
                &ObjectBatch {
                    objects: initial_stored,
                    caught_up: true,
                },
            )
            .unwrap();

        cp_eng
            .set_display_name("OPFS Alice", 1_700_000_000_020)
            .unwrap();
        cp_eng
            .post_comment(
                ws,
                seed_doc,
                None,
                Some(0..4),
                "OPFS comment",
                1_700_000_000_021,
            )
            .unwrap();
        let queued2 =
            refmd_engine::outbox::pending(cp_eng.store().connection(), Scope::Workspace(ws))
                .unwrap();
        let mut extra_stored = Vec::new();
        for item in &queued2 {
            for obj in &item.submission.objects {
                pos += 1;
                extra_stored.push(StoredObject {
                    position: pos,
                    stored: 1_700_000_000_025,
                    object: obj.clone(),
                });
            }
            refmd_engine::outbox::remove(cp_eng.store().connection(), item.id).unwrap();
        }
        cp_eng
            .ingest(
                Scope::Workspace(ws),
                &ObjectBatch {
                    objects: extra_stored,
                    caught_up: true,
                },
            )
            .unwrap();

        let head = cp_eng.workspace(&ws).unwrap().dag().current_heads();
        let wk_id = *cp_eng
            .workspace(&ws)
            .unwrap()
            .current_state()
            .active_workspace_keys
            .iter()
            .next()
            .unwrap();
        let wk = cp_eng
            .load_workspace_key(ws, wk_id)
            .unwrap()
            .expect("active workspace key");
        let acct_seq = cp_eng.account_log(&acct_id).unwrap().sequence();
        let (template_sig, template_ct, signer_cert) = {
            let raw: Vec<u8> = cp_eng
                .store()
                .connection()
                .query_row(
                    "SELECT object FROM objects WHERE scope_kind = 1 AND scope_id = ?1 AND object_type = ?2 LIMIT 1",
                    rusqlite::params![ws.0.as_slice(), ObjectType::UpdateBatchV2.value() as i64],
                    |r| r.get(0),
                )
                .unwrap();
            let obj: refmd_protocol::sync::Object = decode(&raw).unwrap();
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
        let helper_sk = signature::SigningKey::generate(SignatureSuite::MlDsa87).unwrap();
        let rk_secret = [0x6b; 32];
        let mut resources: Vec<(Id, Hash)> = Vec::with_capacity(OPFS_RESOURCES);
        let mut key_batches = Vec::with_capacity(OPFS_RESOURCES / OPFS_PER_KEY_BATCH);
        for chunk_idx in 0..(OPFS_RESOURCES / OPFS_PER_KEY_BATCH) {
            let mut items = Vec::with_capacity(OPFS_PER_KEY_BATCH);
            for offset in 0..OPFS_PER_KEY_BATCH {
                let idx = chunk_idx * OPFS_PER_KEY_BATCH + offset;
                let mut id_bytes = [0u8; 16];
                id_bytes[0..8].copy_from_slice(&(idx as u64 + 1).to_le_bytes());
                id_bytes[8..16].copy_from_slice(&0x3000_u64.to_le_bytes());
                let res_id = Id(id_bytes);
                let item = build_resource_key_item_v2(
                    ws,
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
                ResourceKeysV2::sign(ws, wk_id, signer.clone(), items, &helper_sk).unwrap();
            rk_batch.batch.signature = template_sig.clone();
            key_batches.push(AnyObject::ResourceKeysV2(rk_batch).to_object());
        }

        let existing_count = pos as usize;
        let remaining = OPFS_TOTAL_OBJECTS - existing_count - key_batches.len();
        let mut update_ct = template_ct.clone();
        update_ct.ciphertext = vec![0xa5u8; 512];
        let mut snapshot_ct = template_ct;
        snapshot_ct.ciphertext = vec![0x5au8; 1024];

        cp_eng
            .store_mut()
            .transaction(|tx| -> Result<(), refmd_engine::Error> {
                let mut ins = tx.prepare(
                    "INSERT INTO objects
                       (scope_kind, scope_id, position, part, object_type, stored_at, resource, status, unread, object)
                     VALUES (1, ?1, ?2, 0, ?3, 1700000000100, ?4, 1, 0, ?5)",
                )?;
                for kb in &key_batches {
                    pos += 1;
                    ins.execute(rusqlite::params![
                        ws.0.as_slice(),
                        pos as i64,
                        kb.object_type.value() as i64,
                        Option::<&[u8]>::None,
                        encode(kb),
                    ])?;
                }
                for i in 0..remaining {
                    pos += 1;
                    let (res_id, rk_id) = resources[i % resources.len()];
                    let seq = (i / resources.len()) as u64 + 1;
                    let header = ContentHeaderV2 {
                        workspace: ws,
                        resource: res_id,
                        resource_key_id: rk_id,
                        signer: signer.clone(),
                        sequence: seq,
                    };
                    let obj = if i % 10 == 9 {
                        AnyObject::SnapshotV2(Signed {
                            tbs: SnapshotContentV2 {
                                header,
                                covers: Vec::new(),
                                ciphertext: snapshot_ct.clone(),
                            },
                            signature: template_sig.clone(),
                        })
                        .to_object()
                    } else {
                        AnyObject::UpdateBatchV2(Signed {
                            tbs: UpdateBatchContentV2 {
                                header,
                                ciphertext: update_ct.clone(),
                            },
                            signature: template_sig.clone(),
                        })
                        .to_object()
                    };
                    ins.execute(rusqlite::params![
                        ws.0.as_slice(),
                        pos as i64,
                        obj.object_type.value() as i64,
                        Some(res_id.0.as_slice()),
                        encode(&obj),
                    ])?;
                }
                tx.execute(
                    "UPDATE cursors SET position = ?1 WHERE scope_kind = 1 AND scope_id = ?2",
                    rusqlite::params![pos as i64, ws.0.as_slice()],
                )?;
                tx.execute("DELETE FROM workspace_checkpoints", [])?;
                Ok(())
            })
            .unwrap();
        drop(cp_eng);

        // First open populates `workspace_checkpoints` automatically (`replayed >= 32`).
        let (first_open_eng, uncheckpointed_ms) =
            time_ms(|| Engine::open(Store::open(&cp_db, &cp_key).unwrap()).unwrap());
        drop(first_open_eng);

        // Warmup + 5 timed steady-state OPFS checkpointed reopens + indexed queries.
        {
            let warm = Engine::open(Store::open(&cp_db, &cp_key).unwrap()).unwrap();
            assert_eq!(warm.workspaces().unwrap().len(), 1);
            drop(warm);
        }
        let mut reopen_samples = Vec::with_capacity(5);
        for _ in 0..5 {
            let (_, took) = time_ms(|| {
                let reopened = Engine::open(Store::open(&cp_db, &cp_key).unwrap()).unwrap();
                assert_eq!(black_box(reopened.workspaces().unwrap()).len(), 1);
                assert_eq!(
                    black_box(reopened.person_name(acct_id)).as_deref(),
                    Some("OPFS Alice")
                );
                assert!(black_box(reopened.missing_accounts(ws).unwrap()).is_empty());
                assert_eq!(black_box(reopened.comments(ws, seed_doc).unwrap()).len(), 1);
                let _ = black_box(reopened.notifications().unwrap());
                let _ = black_box(reopened.audit_log(ws).unwrap());
                let _ = black_box(reopened.workspace_attachments(ws).unwrap());
                drop(reopened);
            });
            reopen_samples.push(took);
        }
        emit_wasm_metric(
            "web.opfs_reopen_checkpointed",
            "WASM OPFS Engine::open() + indexed query sweep on 3,000-object checkpointed store",
            None,
            reopen_samples,
            None,
            serde_json::json!({
                "objects": OPFS_TOTAL_OBJECTS,
                "resources": OPFS_RESOURCES,
                "uncheckpointed_first_open_ms": (uncheckpointed_ms * 100.0).round() / 100.0,
            }),
        );
    }
}
