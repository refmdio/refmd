#![no_main]

use libfuzzer_sys::fuzz_target;
use refmd_engine::document::{Document, sanitize_attachment_name};

const LOCAL_PEER: u64 = 100;
const REMOTE_PEER: u64 = 200;

fuzz_target!(|data: &[u8]| {
    let Some((&mode, payload)) = data.split_first() else {
        return;
    };

    match mode % 5 {
        // Fuzz `Document::import_from` with strict peer-isolation invariant.
        0 => {
            let mut doc = Document::fuzz_new(LOCAL_PEER).expect("new document");
            let _ = doc.fuzz_import_from(payload, REMOTE_PEER);
            for peer in doc.fuzz_oplog_peers() {
                assert!(
                    peer == LOCAL_PEER || peer == REMOTE_PEER,
                    "foreign peer {peer} entered oplog"
                );
            }
            let _ = doc.title();
            let _ = doc.body().to_string();
            let _ = doc.fuzz_snapshot();
        }
        // Fuzz `Document::import_state` (snapshot import).
        1 => {
            let mut doc = Document::fuzz_new(LOCAL_PEER).expect("new document");
            let _ = doc.fuzz_import_state(payload);
            let _ = doc.title();
            let _ = doc.body().to_string();
            let _ = doc.fuzz_snapshot();
        }
        // Fuzz `Document::load` (stored snapshot + appended updates).
        2 => {
            let split = payload.len() / 2;
            let (state, update) = payload.split_at(split);
            if let Ok(doc) = Document::fuzz_load(state, &[update.to_vec()], LOCAL_PEER) {
                let _ = doc.title();
                let _ = doc.body().to_string();
                let _ = doc.fuzz_snapshot();
            }
        }
        // Fuzz `Document::cursor_offset` and `Document::cursor_range` with arbitrary cursor bytes.
        3 => {
            let doc = Document::fuzz_new(LOCAL_PEER).expect("new document");
            let _ = doc.replace_body("Hello, RefMD! Line two.\n");
            let split = payload.len() / 2;
            let (first, second) = payload.split_at(split);
            let _ = doc.cursor_offset(payload);
            let _ = doc.cursor_offset(first);
            let _ = doc.cursor_range(first, second);
        }
        // Fuzz `sanitize_attachment_name` and verify path-safety invariants.
        _ => {
            if let Ok(name) = std::str::from_utf8(payload) {
                let safe = sanitize_attachment_name(name);
                assert!(!safe.is_empty());
                assert!(!safe.contains('/'));
                assert!(!safe.contains('\\'));
                assert!(!safe.starts_with('.'));
            }
        }
    }
});
