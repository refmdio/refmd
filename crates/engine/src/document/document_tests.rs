//! Tests of how documents are stored.

use rusqlite::params;

use super::{COMPACT_UPDATES, KIND_FOLDER, KIND_MARKDOWN};
use crate::store::{DatabaseKey, Store};
use crate::testing::LocalServer;
use crate::{Engine, Id};

fn count(engine: &Engine, table: &str, resource: Id) -> i64 {
    engine
        .store()
        .connection()
        .query_row(
            &format!("SELECT count(*) FROM {table} WHERE resource = ?1"),
            params![resource.0.to_vec()],
            |row| row.get(0),
        )
        .unwrap()
}

fn search_entries(engine: &Engine, resource: Id) -> i64 {
    // The search index's own columns are not indexed, so this scans it;
    // tests only.
    count(engine, "search", resource)
}

#[test]
fn changes_are_appended_and_compacted_and_reload_whole() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.db");
    let key = DatabaseKey::generate().unwrap();
    let mut server = LocalServer::default();
    let mut engine = Engine::open(Store::open(&path, &key).unwrap()).unwrap();
    engine.create_account(1).unwrap();
    server.sync(&mut engine).unwrap();
    let workspace = engine.create_workspace("Notes", 2).unwrap();
    server.sync(&mut engine).unwrap();
    let document = engine
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    // The first save stores a snapshot; later ones append updates.
    assert_eq!(count(&engine, "document_states", document), 1);
    assert_eq!(count(&engine, "document_updates", document), 0);

    let mut text = String::new();
    for i in 0..(COMPACT_UPDATES as usize + 10) {
        text.push(char::from(b'a' + (i % 26) as u8));
        engine
            .set_document_text(workspace, document, &text, 4)
            .unwrap();
        let appended = count(&engine, "document_updates", document);
        // A snapshot replaces the updates once there are enough of them.
        assert!(
            appended < i64::from(COMPACT_UPDATES),
            "{appended} after {i}"
        );
        assert_eq!(engine.document_text(workspace, document).unwrap(), text);
    }
    assert!(count(&engine, "document_updates", document) > 0);

    // A rename changes the metadata row; the search entry is replaced, not
    // added to, when the document is indexed.
    engine
        .rename_document(workspace, document, "Roadmap", 5)
        .unwrap();
    assert_eq!(search_entries(&engine, document), 0);
    assert_eq!(engine.index_documents().unwrap(), 1);
    assert_eq!(engine.index_documents().unwrap(), 0);
    assert_eq!(search_entries(&engine, document), 1);
    engine
        .set_document_text(workspace, document, &format!("{text} zanzibar"), 6)
        .unwrap();
    let hits = engine.search("zanzibar").unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].title, "Roadmap");
    assert_eq!(search_entries(&engine, document), 1);

    // Everything is there after reopening the store.
    drop(engine);
    let mut engine = Engine::open(Store::open(&path, &key).unwrap()).unwrap();
    assert_eq!(
        engine.document_text(workspace, document).unwrap(),
        format!("{text} zanzibar")
    );
    let listed = engine.documents(workspace).unwrap();
    assert_eq!(listed[0].title, "Roadmap");

    // Forgetting the document removes its state, updates, and entry.
    engine.forget_document(workspace, document).unwrap();
    for table in [
        "documents",
        "document_states",
        "document_updates",
        "search_pending",
    ] {
        assert_eq!(count(&engine, table, document), 0, "{table}");
    }
    assert_eq!(search_entries(&engine, document), 0);
}

#[test]
fn searches_answer_from_the_index_while_documents_wait() {
    let mut server = LocalServer::default();
    let mut engine =
        Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap();
    engine.create_account(1).unwrap();
    server.sync(&mut engine).unwrap();
    let workspace = engine.create_workspace("Notes", 2).unwrap();
    server.sync(&mut engine).unwrap();
    for i in 0..40 {
        let document = engine
            .create_document(workspace, &format!("Note {i}"), KIND_MARKDOWN, None, 3)
            .unwrap();
        engine
            .set_document_text(workspace, document, "zanzibar", 3)
            .unwrap();
    }
    assert_eq!(engine.index_pending_count().unwrap(), 40);

    // A search indexes a few documents itself and answers from the index.
    assert_eq!(engine.search("zanzibar").unwrap().len(), 32);
    assert_eq!(engine.index_pending_count().unwrap(), 8);

    // Background indexing does the rest, a batch at a time.
    assert!(!engine.index_in_background().unwrap());
    assert_eq!(engine.index_pending_count().unwrap(), 0);
    assert_eq!(engine.search("zanzibar").unwrap().len(), 40);
}

#[test]
fn search_supports_fzf_extended_syntax_paths_tags_and_fuzzy_bodies() {
    let mut server = LocalServer::default();
    let mut engine =
        Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap();
    engine.create_account(1).unwrap();
    server.sync(&mut engine).unwrap();
    let workspace = engine.create_workspace("Work", 2).unwrap();
    server.sync(&mut engine).unwrap();

    let folder = engine
        .create_document(workspace, "Architecture", KIND_FOLDER, None, 3)
        .unwrap();
    let sync_doc = engine
        .create_document(workspace, "Sync Protocol", KIND_MARKDOWN, Some(folder), 3)
        .unwrap();
    engine
        .set_document_text(
            workspace,
            sync_doc,
            "end-to-end encrypted zanzibar design",
            3,
        )
        .unwrap();
    engine
        .set_document_tags(workspace, sync_doc, &["core".into(), "spec".into()], 3)
        .unwrap();

    let draft_doc = engine
        .create_document(workspace, "Sync Draft", KIND_MARKDOWN, Some(folder), 3)
        .unwrap();
    engine
        .set_document_text(workspace, draft_doc, "temporary draft notes", 3)
        .unwrap();
    engine
        .set_document_tags(workspace, draft_doc, &["core".into(), "draft".into()], 3)
        .unwrap();

    let retro_doc = engine
        .create_document(workspace, "Q4 Retrospective", KIND_MARKDOWN, None, 3)
        .unwrap();
    engine
        .set_document_text(workspace, retro_doc, "milestones and metrics", 3)
        .unwrap();

    let titles = |q: &str| -> Vec<String> {
        engine
            .search(q)
            .unwrap()
            .into_iter()
            .map(|h| h.title)
            .collect()
    };

    // Fuzzy subsequence on title ranks word-boundary initials ("Sync Protocol")
    // ahead of mid-word matches ("Q4 Retrospective"), and unique subsequences
    // narrow to the exact document:
    assert_eq!(titles("sp")[0], "Sync Protocol");
    assert_eq!(titles("syp"), vec!["Sync Protocol"]);

    // Negation `!` excludes matching titles/bodies:
    assert_eq!(titles("sync !draft"), vec!["Sync Protocol"]);

    // Prefix `^` and suffix `$`:
    assert_eq!(titles("^q4"), vec!["Q4 Retrospective"]);
    assert_eq!(titles("protocol$"), vec!["Sync Protocol"]);

    // OR operator `|`:
    let or_hits = titles("retrospective | protocol");
    assert_eq!(or_hits.len(), 2);
    assert!(or_hits.contains(&"Sync Protocol".to_owned()));
    assert!(or_hits.contains(&"Q4 Retrospective".to_owned()));

    // Combining folder path + body term:
    assert_eq!(titles("arch zanzibar"), vec!["Sync Protocol"]);

    // Combining `#tag` + `!#tag` + fuzzy terms:
    assert_eq!(titles("#core !#draft sync"), vec!["Sync Protocol"]);

    // Fuzzy subsequence inside body text on small vaults:
    assert_eq!(titles("znbr"), vec!["Sync Protocol"]);
}

#[test]
fn byte_bounded_search_and_background_indexing_make_forward_progress_on_large_docs() {
    let mut server = LocalServer::default();
    let mut engine =
        Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap();
    engine.create_account(1).unwrap();
    server.sync(&mut engine).unwrap();
    let workspace = engine.create_workspace("LargeIndex", 2).unwrap();
    server.sync(&mut engine).unwrap();

    // Queue 3 x 150 KiB docs and 1 x 300 KiB doc (> 256 KiB slice budget).
    let chunk_150k = "quartz ".repeat(22_000);
    let chunk_300k = "zephyr ".repeat(44_000);
    for i in 0..3 {
        let d = engine
            .create_document(workspace, &format!("Big {i}"), KIND_MARKDOWN, None, 3)
            .unwrap();
        engine
            .set_document_text(workspace, d, &chunk_150k, 3)
            .unwrap();
    }
    let huge = engine
        .create_document(workspace, "Huge 300k", KIND_MARKDOWN, None, 3)
        .unwrap();
    engine
        .set_document_text(workspace, huge, &chunk_300k, 3)
        .unwrap();
    assert_eq!(engine.index_pending_count().unwrap(), 4);

    // Pre-search synchronous indexing stops after 1st 150 KiB doc (>= 128 KiB budget).
    let _ = engine.search("quartz").unwrap();
    assert_eq!(engine.index_pending_count().unwrap(), 3);

    // Background slices bound cumulative body bytes to 256 KiB while always
    // advancing by at least 1 doc (including the 300 KiB note) until 0 remain.
    let mut slices = 0usize;
    while engine.index_in_background().unwrap() {
        slices += 1;
        assert!(
            slices <= 10,
            "background indexing must always make forward progress"
        );
    }
    assert_eq!(engine.index_pending_count().unwrap(), 0);
    assert_eq!(engine.search("zephyr").unwrap().len(), 1);
    assert_eq!(engine.search("quartz").unwrap().len(), 3);
}
