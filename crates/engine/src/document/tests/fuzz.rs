//! Byte-level and structure-aware fuzzing of Loro CRDT collaborative update
//! and snapshot imports (`Document::import_from`, `Document::import_state`,
//! and `Document::load`), cursors, and attachment filename sanitization.
//!
//! Enforces three security/robustness invariants on untrusted CRDT blobs:
//! 1. Importing arbitrary or mutated bytes never panics.
//! 2. `import_from(_, peer)` never admits operations belonging to any peer
//!    other than `peer` (including mixed-peer blobs and out-of-order updates).
//! 3. Failed or rejected imports never leave the document unreadable or
//!    un-exportable.

use proptest::prelude::*;

use super::*;
use crate::testing::mutate_blob;

fn loro_prefixed_bytes() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        prop::collection::vec(any::<u8>(), 0..512),
        (
            prop::sample::select(vec![
                b"loro".to_vec(),
                b"loro\x00\x00\x00\x00".to_vec(),
                b"loro\xff\xff\xff\xff".to_vec(),
            ]),
            prop::collection::vec(any::<u8>(), 0..512),
        )
            .prop_map(|(mut prefix, rest)| {
                prefix.extend_from_slice(&rest);
                prefix
            }),
    ]
}

fn assert_document_readable(doc: &Document) {
    let _ = doc.title();
    let _ = doc.kind();
    let _ = doc.body().to_string();
    let _ = doc.tags();
    let _ = doc.all_plugin_data();
    let _ = doc.changes();
    assert!(doc.snapshot().is_ok());
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })]

    /// Arbitrary and `loro`-header-prefixed bytes fed to `import_from` must
    /// never panic, never introduce foreign peers, and never corrupt the doc.
    #[test]
    fn fuzz_import_from_arbitrary_bytes(
        local_peer in 1u64..1000,
        remote_peer in 1001u64..2000,
        bytes in loro_prefixed_bytes(),
    ) {
        let mut doc = Document::new(local_peer).expect("new document");
        doc.set_title("Baseline").expect("set title");
        doc.replace_body("Initial text").expect("set body");
        let _ = doc.take_update().expect("take baseline update");

        let _ = doc.import_from(&bytes, remote_peer);

        // No peer other than `local_peer` or `remote_peer` may appear in oplog.
        for peer in doc.doc.oplog_vv().keys() {
            prop_assert!(*peer == local_peer || *peer == remote_peer);
        }
        assert_document_readable(&doc);
    }

    /// Arbitrary and `loro`-header-prefixed bytes fed to `import_state` must
    /// never panic and must keep the document readable.
    #[test]
    fn fuzz_import_state_arbitrary_bytes(
        local_peer in 1u64..1000,
        bytes in loro_prefixed_bytes(),
    ) {
        let mut doc = Document::new(local_peer).expect("new document");
        doc.set_title("Baseline").expect("set title");
        doc.replace_body("Initial text").expect("set body");

        let _ = doc.import_state(&bytes);
        assert_document_readable(&doc);
    }

    /// Arbitrary stored snapshot/update pairs fed to `Document::load` must
    /// return clean errors instead of panicking.
    #[test]
    fn fuzz_load_corrupted_storage_never_panics(
        peer in 1u64..1000,
        state in loro_prefixed_bytes(),
        update in loro_prefixed_bytes(),
    ) {
        let _ = Document::load(&state, &[update], peer);
    }

    /// Random multiline edit sequences from two peers must enforce strict peer
    /// isolation: an update produced by `foreign_peer` (or containing mixed
    /// operations) must never be accepted under `allowed_peer`.
    #[test]
    fn fuzz_peer_isolation_on_updates_and_mixed_batches(
        text_a in "(?s).{0,128}",
        text_b in "(?s).{0,128}",
    ) {
        let local_peer = 10;
        let allowed_peer = 20;
        let foreign_peer = 30;

        let mut peer_a = Document::new(allowed_peer).expect("peer a");
        peer_a.set_title("A").expect("title a");
        peer_a.replace_body(&text_a).expect("body a");
        let update_a = peer_a.take_update().expect("take a").expect("non-empty a");

        let mut peer_b = Document::new(foreign_peer).expect("peer b");
        peer_b.set_title("B").expect("title b");
        peer_b.replace_body(&text_b).expect("body b");
        let update_b = peer_b.take_update().expect("take b").expect("non-empty b");

        // 1. Update strictly from `foreign_peer` must be rejected under `allowed_peer`.
        let mut receiver = Document::new(local_peer).expect("receiver");
        let res = receiver.import_from(&update_b, allowed_peer);
        prop_assert!(!matches!(res, Ok(true)));
        prop_assert!(!receiver.doc.oplog_vv().contains_key(&foreign_peer));

        // 2. Snapshot exported from `allowed_peer` must be rejected by `import_from`
        //    (which only accepts `EncodedBlobMode::Updates`).
        let snap_a = peer_a.snapshot().expect("snap a");
        prop_assert_eq!(receiver.import_from(&snap_a, allowed_peer).expect("mode check"), false);

        // 3. Updates blob passed to `import_state` must be rejected (mode mismatch).
        prop_assert_eq!(receiver.import_state(&update_a).expect("mode check"), false);

        // 4. Mixed-peer update blob containing both `allowed_peer` and `foreign_peer`
        //    operations must be rejected under `allowed_peer`.
        let merged_doc = LoroDoc::new();
        merged_doc.import(&update_a).expect("import a");
        merged_doc.import(&update_b).expect("import b");
        let mixed_update = merged_doc
            .export(ExportMode::all_updates())
            .expect("export mixed updates");
        let mixed_res = receiver.import_from(&mixed_update, allowed_peer);
        prop_assert!(!matches!(mixed_res, Ok(true)));
        prop_assert!(!receiver.doc.oplog_vv().contains_key(&foreign_peer));

        // 5. Legitimate update from `allowed_peer` succeeds.
        prop_assert_eq!(receiver.import_from(&update_a, allowed_peer).expect("valid import"), true);
        prop_assert!(receiver.doc.oplog_vv().contains_key(&allowed_peer));
        prop_assert!(!receiver.doc.oplog_vv().contains_key(&foreign_peer));
        assert_document_readable(&receiver);
    }

    /// Fuzzes `Document::cursor_offset` and `Document::cursor_range` with
    /// arbitrary and mutated cursor byte slices over multiline bodies.
    #[test]
    fn fuzz_document_cursors_never_panic(
        body in "(?s).{0,128}",
        cursor_a in prop::collection::vec(any::<u8>(), 0..128),
        cursor_b in prop::collection::vec(any::<u8>(), 0..128),
        op in any::<u8>(),
        pos in any::<usize>(),
        extra in prop::collection::vec(any::<u8>(), 0..16),
    ) {
        let doc = Document::new(42).expect("doc");
        doc.replace_body(&body).expect("replace body");

        let _ = doc.cursor_offset(&cursor_a);
        if let Some(range) = doc.cursor_range(&cursor_a, &cursor_b) {
            prop_assert!(range.start <= range.end);
        }

        // Also mutate genuine encoded cursors from this document.
        if let Some(valid_cursor) = doc.cursor_at(0) {
            let mutated = mutate_blob(&valid_cursor, op, pos, &extra);
            let _ = doc.cursor_offset(&mutated);
            if let Some(range) = doc.cursor_range(&mutated, &valid_cursor) {
                prop_assert!(range.start <= range.end);
            }
            if let Some(range) = doc.cursor_range(&valid_cursor, &mutated) {
                prop_assert!(range.start <= range.end);
            }
        }
    }

    /// Fuzzes `sanitize_attachment_name` across arbitrary Unicode strings and
    /// verifies path-safety, character-class, length, and idempotency invariants.
    #[test]
    fn fuzz_sanitize_attachment_name_invariants(
        name in any::<String>(),
    ) {
        let out = sanitize_attachment_name(&name);
        prop_assert!(!out.is_empty());
        prop_assert!(!out.contains('/'));
        prop_assert!(!out.contains('\\'));
        prop_assert_ne!(out.as_str(), ".");
        prop_assert_ne!(out.as_str(), "..");
        prop_assert!(!out.starts_with('.'));
        prop_assert!(!out.ends_with('.'));
        prop_assert!(!out.chars().any(|c| c.is_control() || c == '\0'));
        prop_assert!(out.len() <= name.len().max("attachment".len()));
        prop_assert_eq!(sanitize_attachment_name(&out), out);
    }
}

/// Dense deterministic mutation sweep over genuine Loro updates (including
/// body, title, tags, plugin data, and out-of-order causal updates) and
/// snapshots.
#[test]
fn fuzz_mutated_valid_loro_updates_and_snapshots() {
    let local_peer = 100;
    let remote_peer = 200;
    let foreign_peer = 300;

    // Build a realistic document with body, title, tags, and plugin data.
    let mut writer = Document::new(remote_peer).expect("writer");
    writer.set_title("Design Doc").expect("title");
    writer.set_meta("type", "markdown").expect("kind");
    writer
        .replace_body("# Heading\n\nParagraph with **bold**, `code`, and [[Link]].\n")
        .expect("body");
    writer
        .set_tags(&["security".to_owned(), "crdt".to_owned()])
        .expect("tags");
    writer
        .set_plugin_data("journal", Some(r#"{"date":"2026-12-18"}"#))
        .expect("plugin");
    let update1 = writer.take_update().expect("take 1").expect("non-empty 1");

    // Second causally dependent update (out-of-order if imported without update1).
    writer
        .replace_body("# Heading\n\nUpdated paragraph with second revision.\n")
        .expect("body 2");
    let update2 = writer.take_update().expect("take 2").expect("non-empty 2");
    let valid_snapshot = writer.snapshot().expect("snapshot");

    // Out-of-order update from a foreign peer whose dependency is missing
    // (exercises `status.pending` / `partial_end_vv` filtering).
    let mut foreign_writer = Document::new(foreign_peer).expect("foreign");
    foreign_writer.replace_body("first").expect("f1");
    let _foreign_u1 = foreign_writer.take_update().expect("ft1");
    foreign_writer.replace_body("second").expect("f2");
    let foreign_u2 = foreign_writer
        .take_update()
        .expect("ft2")
        .expect("non-empty f2");

    let mut target = Document::new(local_peer).expect("target");
    assert!(!matches!(
        target.import_from(&foreign_u2, remote_peer),
        Ok(true)
    ));
    assert!(!target.doc.oplog_vv().contains_key(&foreign_peer));

    let mut rng: u64 = 0xC0DE_D00D_1234_5678u64;
    let mut next_u64 = || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };

    for _ in 0..512 {
        let op = next_u64() as u8;
        let pos = next_u64() as usize;
        let extra_len = (next_u64() as usize) % 24;
        let extra: Vec<u8> = (0..extra_len).map(|_| next_u64() as u8).collect();

        // Mutate update1 and update2 and import into fresh receiver.
        let mutated_u1 = mutate_blob(&update1, op, pos, &extra);
        let mutated_u2 = mutate_blob(&update2, op.wrapping_add(1), pos, &extra);
        let mutated_snap = mutate_blob(&valid_snapshot, op.wrapping_add(2), pos, &extra);

        let mut doc = Document::new(local_peer).expect("doc");
        doc.set_title("Local").expect("local title");
        let _ = doc.import_from(&mutated_u1, remote_peer);
        let _ = doc.import_from(&mutated_u2, remote_peer);
        for peer in doc.doc.oplog_vv().keys() {
            assert!(*peer == local_peer || *peer == remote_peer);
        }
        assert_document_readable(&doc);

        let mut snap_doc = Document::new(local_peer).expect("snap_doc");
        let _ = snap_doc.import_state(&mutated_snap);
        assert_document_readable(&snap_doc);

        let _ = Document::load(&mutated_snap, &[mutated_u1], local_peer);
    }
}
