#![allow(dead_code)]

use std::path::Path;
pub(crate) use std::time::{Duration, Instant};

pub(crate) use refmd_engine::document::{KIND_FOLDER, KIND_MARKDOWN};
pub(crate) use refmd_engine::members::Intent;
pub(crate) use refmd_engine::store::{DatabaseKey, Store};
pub(crate) use refmd_engine::testing::LocalServer;
pub(crate) use refmd_engine::{Engine, Id, Scope};
pub(crate) use refmd_perf_support::{Corpus, Rng, is_full_mode, time};
pub(crate) use refmd_protocol::authorization::KeyReplacementReason;

pub(crate) fn now() -> u64 {
    refmd_perf_support::now_millis()
}

pub(crate) fn open_engine(path: &Path, key: &DatabaseKey) -> Engine {
    Engine::open(Store::open(path, key).unwrap()).unwrap()
}

pub(crate) fn person(server: &mut LocalServer, path: &Path) -> (Engine, Id, DatabaseKey) {
    let key = DatabaseKey::generate().unwrap();
    let mut engine = open_engine(path, &key);
    let account = engine.create_account(now()).unwrap().account;
    server.sync(&mut engine).unwrap();
    (engine, account, key)
}

pub(crate) fn learn(engine: &mut Engine, other: &Engine) {
    let account = other.account().unwrap().unwrap();
    for record in other.account_records(account).unwrap() {
        engine.add_account_record(account, &record).unwrap();
    }
}

pub(crate) fn role(engine: &Engine, workspace: Id, name: &str) -> Id {
    engine
        .roles(workspace)
        .unwrap()
        .into_iter()
        .find(|(_, role, _)| role == name)
        .unwrap()
        .0
}

pub(crate) fn ms(duration: Duration) -> f64 {
    refmd_perf_support::duration_ms(duration)
}

pub(crate) fn report(name: &str, samples: Vec<Duration>) {
    refmd_perf_support::report_durations(name, &samples);
}

/// Audits `EXPLAIN QUERY PLAN` for `sql`, returning `(has_bad_plan, joined_plan)`.
///
/// Flags a bad plan whenever:
/// 1. `EXPLAIN QUERY PLAN` fails or produces no plan rows,
/// 2. Any step performs a full table or full-index `SCAN ` (excluding 1-row CTE
///    co-routine steps `SCAN CONSTANT ROW` / `SCAN ws`),
/// 3. Any step allocates a temporary sort/group structure (`USE TEMP B-TREE`), or
/// 4. Any expected index name or bound column predicate in `required_bindings`
///    (such as `"object_type="`, `"resource="`, `"kind="`, `"title="`) is absent
///    from the `SEARCH` steps (catching prefix-only PK range scans!).
pub(crate) fn sqlite_plan_has_scan(
    connection: &rusqlite::Connection,
    sql: &str,
    required_bindings: &[&str],
) -> (bool, String) {
    let explain = format!("EXPLAIN QUERY PLAN {sql}");
    let Ok(mut stmt) = connection.prepare(&explain) else {
        return (true, "prepare_error".into());
    };
    let rows: Vec<String> = stmt
        .query_map([], |row| row.get::<_, String>(3))
        .ok()
        .map(|it| it.filter_map(Result::ok).collect())
        .unwrap_or_default();
    if rows.is_empty() {
        return (true, "empty_plan".into());
    }
    let joined = rows.join(" | ");
    let has_full_scan = rows.iter().any(|detail| {
        detail.starts_with("SCAN ") && detail != "SCAN CONSTANT ROW" && detail != "SCAN ws"
    });
    let has_temp_btree = rows.iter().any(|detail| detail.contains("USE TEMP B-TREE"));
    let missing_binding = required_bindings.iter().any(|req| {
        !rows
            .iter()
            .any(|detail| detail.contains("SEARCH ") && detail.contains(req))
    });
    (has_full_scan || has_temp_btree || missing_binding, joined)
}

pub(crate) fn read_peak_rss_bytes() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmHWM:") {
            let kib: u64 = rest.split_whitespace().next()?.parse().ok()?;
            return Some(kib * 1024);
        }
    }
    None
}

pub(crate) fn profile(on: bool) {
    let Ok(path) = std::env::var("REFMD_PERF_CTL") else {
        return;
    };
    use std::io::Write;
    if let Ok(mut fifo) = std::fs::OpenOptions::new().write(true).open(path) {
        let _ = fifo.write_all(if on { b"enable\n" } else { b"disable\n" });
    }
    if let Ok(ack) = std::env::var("REFMD_PERF_ACK") {
        let mut buffer = [0u8; 5];
        if let Ok(mut fifo) = std::fs::File::open(ack) {
            use std::io::Read;
            let _ = fifo.read(&mut buffer);
        }
    }
}

pub(crate) fn phase(name: &str, on: bool) {
    if std::env::var("REFMD_PERF_PHASE").is_ok_and(|phase| phase == name) {
        profile(on);
    }
}

pub(crate) fn grow_document(
    engine: &mut Engine,
    workspace: Id,
    document: Id,
    corpus: &Corpus,
    rng: &mut Rng,
    size: usize,
    edits: usize,
) {
    let mut text = String::new();
    let step = size / edits;
    for i in 0..edits {
        while text.len() < (i + 1) * step {
            text.push_str(&corpus.sentence(rng));
            text.push(if rng.below(4) == 0 { '\n' } else { ' ' });
        }
        engine
            .set_document_text(workspace, document, &text, now())
            .unwrap();
    }
}
